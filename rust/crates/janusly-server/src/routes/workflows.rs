use std::collections::{BTreeSet, HashMap, HashSet};

use axum::body::Body;
use axum::extract::{Extension, Path, State};
use axum::http::{HeaderMap, Method, Response, StatusCode, Uri};
use chrono::{Duration, Utc};
use janusly_core::rbac::{
    ACTOR_AGENT, ACTOR_AI, ACTOR_PERSON, JANUSLY_AI_ACTOR_ID, JANUSLY_AI_NAME, Role, actor_kind_of,
};
use janusly_core::wire::{
    BEFORE_ID_SENTINEL, escape_like_pattern, format_millis_utc, parse_events_cursor,
    parse_text_search_query, raw_or_null,
};
use janusly_db::auth as db_auth;
use janusly_db::workflows::{self as db_wf, ListWorkflowsParams, WorkflowRow, WorkflowVersionRow};
use serde::Serialize;
use serde_json::value::RawValue;
use serde_json::{Map, Value};

use crate::auth::{AuthContext, RouteGate};
use crate::response::{OpResult, write_unversioned, write_versioned};
use crate::routes::{authenticate_and_gate, query_first, query_pairs};
use crate::{AppState, RequestId};

const WORKFLOWS_READ_GATE: RouteGate = RouteGate {
    role: Some(Role::Viewer),
    permission: Some("workflows.read"),
};
const WORKFLOW_VERSIONS_PAGE_DEFAULT: i32 = 50;
const WORKFLOW_VERSIONS_PAGE_MAX: i32 = 200;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct WorkflowListItemView {
    id: String,
    org_id: String,
    name: String,
    created_by: Option<String>,
    created_at: Option<String>,
    last_run_status: Option<String>,
    last_run_at: Option<String>,
    run_count: i32,
    buffered_trigger_count: i32,
    open_failure_count: i32,
    current_version: i32,
    status: String,
    paused_reason: Option<String>,
    tags: Vec<String>,
    folder: Option<String>,
    deleted_at: Option<String>,
    production_version: i32,
    rollout: Option<WorkflowListRolloutView>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct WorkflowListRolloutView {
    status: String,
    traffic_percent: i32,
}

#[derive(Serialize)]
struct ActorView {
    id: Option<String>,
    kind: &'static str,
    name: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct VersionView {
    id: String,
    org_id: String,
    workflow_id: String,
    version: i32,
    dag_json: Box<RawValue>,
    slo_json: Box<RawValue>,
    upstream_health_sources: Box<RawValue>,
    created_by: Option<String>,
    created_at: Option<String>,
    source: String,
    actor: ActorView,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct VersionSnapshotView {
    dag_json: Box<RawValue>,
    id: String,
    version: i32,
    workflow_id: String,
}

pub async fn list_workflows_v1(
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
        WORKFLOWS_READ_GATE,
    )
    .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_versioned(&req_id, list_workflows_core(&state, &uri, &ctx).await)
}

pub async fn list_workflows_unversioned(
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
        WORKFLOWS_READ_GATE,
    )
    .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_unversioned(list_workflows_core(&state, &uri, &ctx).await)
}

pub async fn latest_workflow_v1(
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
        WORKFLOWS_READ_GATE,
    )
    .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_versioned(&req_id, latest_workflow_core(&state, &uri, &ctx).await)
}

pub async fn latest_workflow_unversioned(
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
        WORKFLOWS_READ_GATE,
    )
    .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_unversioned(latest_workflow_core(&state, &uri, &ctx).await)
}

pub async fn list_versions_v1(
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
        WORKFLOWS_READ_GATE,
    )
    .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_versioned(&req_id, list_versions_core(&state, &uri, &ctx).await)
}

pub async fn list_versions_unversioned(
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
        WORKFLOWS_READ_GATE,
    )
    .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_unversioned(list_versions_core(&state, &uri, &ctx).await)
}

pub async fn get_version_snapshot_v1(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(version_id): Path<String>,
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
        WORKFLOWS_READ_GATE,
    )
    .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_versioned(
        &req_id,
        version_snapshot_core(&state, &uri, &ctx, &version_id).await,
    )
}

async fn list_workflows_core(state: &AppState, uri: &Uri, ctx: &AuthContext) -> OpResult {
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

    let mut tags = Vec::with_capacity(20);
    let mut seen_tags = HashSet::with_capacity(20);
    for (k, v) in &pairs {
        if k != "tag" {
            continue;
        }
        let tag = v.trim();
        if tag.is_empty() || tag.len() > 40 {
            continue;
        }
        if seen_tags.insert(tag.to_owned()) {
            tags.push(tag.to_owned());
            if tags.len() == 20 {
                break;
            }
        }
    }

    let folder = query_first(&pairs, "folder")
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 60)
        .map(str::to_owned);

    let search_pattern = if let Some(raw_q) = query_first(&pairs, "q") {
        match parse_text_search_query(raw_q, "q") {
            Ok(s) if s.is_empty() => None,
            Ok(s) => Some(format!("%{}%", escape_like_pattern(&s))),
            Err(err) => {
                return OpResult::error(
                    StatusCode::BAD_REQUEST,
                    err.code,
                    err.message,
                    Some(err.params),
                );
            }
        }
    } else {
        None
    };

    let rows = match db_wf::list_workflow_rows(
        resolver.pool(),
        ListWorkflowsParams {
            org_id: &ctx.org_id,
            page_limit: limit,
            before_created_at,
            before_id: &before_id,
            tags: &tags,
            folder: folder.as_deref(),
            search_pattern: search_pattern.as_deref(),
        },
    )
    .await
    {
        Ok(r) => r,
        Err(err) => {
            tracing::error!(error = %err, "list_workflow_rows failed");
            return OpResult::internal_error();
        }
    };

    let items: Vec<WorkflowListItemView> = rows.into_iter().map(workflow_item_view).collect();
    OpResult::ok(&items)
}

async fn require_active_workflow(
    state: &AppState,
    uri: &Uri,
    ctx: &AuthContext,
) -> Result<String, OpResult> {
    let Some(resolver) = state.auth.as_ref() else {
        return Err(OpResult::internal_error());
    };
    let pairs = query_pairs(uri);
    let workflow_id = query_first(&pairs, "workflowId").unwrap_or("").trim();
    if workflow_id.is_empty() || workflow_id.len() > 256 {
        let mut params = Map::new();
        params.insert("field".to_owned(), Value::String("workflowId".to_owned()));
        return Err(OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid request body",
            Some(params),
        ));
    }
    match db_wf::workflow_exists_active(resolver.pool(), workflow_id, &ctx.org_id).await {
        Ok(true) => Ok(workflow_id.to_owned()),
        Ok(false) => Err(OpResult::error(
            StatusCode::NOT_FOUND,
            "workflow_not_found",
            "Workflow not found",
            None,
        )),
        Err(_) => Err(OpResult::internal_error()),
    }
}

async fn latest_workflow_core(state: &AppState, uri: &Uri, ctx: &AuthContext) -> OpResult {
    let workflow_id = match require_active_workflow(state, uri, ctx).await {
        Ok(id) => id,
        Err(err) => return err,
    };
    let Some(resolver) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    let row = match db_wf::get_latest_workflow_version(resolver.pool(), &workflow_id, &ctx.org_id)
        .await
    {
        Ok(Some(row)) => row,
        Ok(None) => return OpResult::ok_null(),
        Err(_) => return OpResult::internal_error(),
    };

    let views = match build_version_views(state, ctx, vec![row]).await {
        Ok(v) => v,
        Err(err) => return err,
    };
    OpResult::ok(&views[0])
}

async fn list_versions_core(state: &AppState, uri: &Uri, ctx: &AuthContext) -> OpResult {
    let workflow_id = match require_active_workflow(state, uri, ctx).await {
        Ok(id) => id,
        Err(err) => return err,
    };
    let Some(resolver) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    let pairs = query_pairs(uri);

    let mut page_limit = WORKFLOW_VERSIONS_PAGE_DEFAULT;
    if let Some(raw) = query_first(&pairs, "limit")
        && let Ok(n) = raw.parse::<i32>()
        && (1..=WORKFLOW_VERSIONS_PAGE_MAX).contains(&n)
    {
        page_limit = n;
    }
    let before_version = query_first(&pairs, "beforeVersion")
        .and_then(|raw| raw.parse::<i32>().ok())
        .filter(|&n| n > 0);
    let exact_version = query_first(&pairs, "version")
        .and_then(|raw| raw.parse::<i32>().ok())
        .filter(|&n| n > 0);

    let rows = match db_wf::list_workflow_versions(
        resolver.pool(),
        &workflow_id,
        &ctx.org_id,
        before_version,
        exact_version,
        page_limit,
    )
    .await
    {
        Ok(r) => r,
        Err(_) => return OpResult::internal_error(),
    };

    let views = match build_version_views(state, ctx, rows).await {
        Ok(v) => v,
        Err(err) => return err,
    };
    OpResult::ok(&views)
}

async fn version_snapshot_core(
    state: &AppState,
    uri: &Uri,
    ctx: &AuthContext,
    raw_version_id: &str,
) -> OpResult {
    let workflow_id = match require_active_workflow(state, uri, ctx).await {
        Ok(id) => id,
        Err(err) => return err,
    };
    let version_id = raw_version_id.trim();
    if version_id.is_empty() || version_id.len() > 256 {
        let mut params = Map::new();
        params.insert("field".to_owned(), Value::String("versionId".to_owned()));
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid request body",
            Some(params),
        );
    }
    let Some(resolver) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    let row = match db_wf::get_workflow_version_by_id(
        resolver.pool(),
        version_id,
        &ctx.org_id,
        &workflow_id,
    )
    .await
    {
        Ok(Some(r)) => r,
        Ok(None) => {
            return OpResult::error(
                StatusCode::NOT_FOUND,
                "workflow_version_not_found",
                "Workflow version not found",
                None,
            );
        }
        Err(_) => return OpResult::internal_error(),
    };

    OpResult::ok(&VersionSnapshotView {
        dag_json: raw_or_null(Some(row.dag_json.0)),
        id: row.id,
        version: row.version,
        workflow_id: row.workflow_id,
    })
}

async fn build_version_views(
    state: &AppState,
    ctx: &AuthContext,
    rows: Vec<WorkflowVersionRow>,
) -> Result<Vec<VersionView>, OpResult> {
    let Some(resolver) = state.auth.as_ref() else {
        return Err(OpResult::internal_error());
    };

    let mut people_set = BTreeSet::new();
    let mut agent_set = BTreeSet::new();
    for row in &rows {
        if let Some(actor_id) = row.created_by.as_deref() {
            match actor_kind_of(actor_id) {
                ACTOR_PERSON => {
                    people_set.insert(actor_id.to_owned());
                }
                ACTOR_AGENT => {
                    if let Some(stripped) = actor_id.strip_prefix("agent:") {
                        agent_set.insert(stripped.to_owned());
                    }
                }
                _ => {}
            }
        }
    }

    let mut member_emails: HashMap<String, String> = HashMap::new();
    let mut agent_names: HashMap<String, String> = HashMap::new();

    if !people_set.is_empty() || !agent_set.is_empty() {
        let resolved_role = resolver
            .resolve_role_from_membership(&ctx.org_id, &ctx.membership_role, ctx.mode)
            .await
            .map_err(|_| OpResult::internal_error())?;
        let permissions = resolver
            .effective_permissions(&ctx.org_id, resolved_role.as_ref())
            .await
            .map_err(|_| OpResult::internal_error())?;

        if !people_set.is_empty() && permissions.contains("members.read") {
            let ids: Vec<String> = people_set.into_iter().collect();
            let found = db_auth::list_member_emails(resolver.pool(), &ctx.org_id, &ids)
                .await
                .map_err(|_| OpResult::internal_error())?;
            for m in found {
                member_emails.insert(m.user_id, m.email);
            }
        }
        if !agent_set.is_empty() && permissions.contains("agents.read") {
            let ids: Vec<String> = agent_set.into_iter().collect();
            let found = db_auth::list_agent_client_names(resolver.pool(), &ctx.org_id, &ids)
                .await
                .map_err(|_| OpResult::internal_error())?;
            for a in found {
                agent_names.insert(a.id, a.name);
            }
        }
    }

    let views = rows
        .into_iter()
        .map(|row| {
            let actor = build_actor_view(
                row.created_by.as_deref().unwrap_or(""),
                &member_emails,
                &agent_names,
            );
            VersionView {
                id: row.id,
                org_id: row.org_id,
                workflow_id: row.workflow_id,
                version: row.version,
                dag_json: raw_or_null(Some(row.dag_json.0)),
                slo_json: raw_or_null(None),
                upstream_health_sources: raw_or_null(row.upstream_health_sources.map(|j| j.0)),
                created_by: row.created_by,
                created_at: row.created_at.map(format_millis_utc),
                source: row.source,
                actor,
            }
        })
        .collect();

    Ok(views)
}

fn build_actor_view(
    id: &str,
    member_emails: &HashMap<String, String>,
    agent_names: &HashMap<String, String>,
) -> ActorView {
    let kind = actor_kind_of(id);
    match kind {
        ACTOR_AGENT => {
            let name = id
                .strip_prefix("agent:")
                .and_then(|cid| agent_names.get(cid))
                .filter(|s| !s.is_empty())
                .cloned();
            ActorView {
                id: Some(id.to_owned()),
                kind,
                name,
            }
        }
        ACTOR_PERSON => {
            let name = member_emails.get(id).filter(|s| !s.is_empty()).cloned();
            ActorView {
                id: Some(id.to_owned()),
                kind,
                name,
            }
        }
        ACTOR_AI => ActorView {
            id: Some(id.to_owned()),
            kind,
            name: (id == JANUSLY_AI_ACTOR_ID).then(|| JANUSLY_AI_NAME.to_owned()),
        },
        _ => ActorView {
            id: None,
            kind,
            name: None,
        },
    }
}

fn workflow_item_view(row: WorkflowRow) -> WorkflowListItemView {
    let (production_version, rollout) = workflow_stage(&row);
    let tags: Vec<String> = serde_json::from_str(row.tags.0.get()).unwrap_or_default();
    let last_run_status = if row.last_run_status.is_empty() {
        None
    } else {
        Some(row.last_run_status)
    };

    WorkflowListItemView {
        id: row.id,
        org_id: row.org_id,
        name: row.name,
        created_by: row.created_by,
        created_at: row.created_at.map(format_millis_utc),
        last_run_status,
        last_run_at: row.last_run_at.map(format_millis_utc),
        run_count: row.run_count,
        buffered_trigger_count: row.buffered_trigger_count,
        open_failure_count: row.open_failure_count,
        current_version: row.current_version,
        status: row.status,
        paused_reason: row.paused_reason,
        tags,
        folder: row.folder,
        deleted_at: row.deleted_at.map(format_millis_utc),
        production_version,
        rollout,
    }
}

fn workflow_stage(row: &WorkflowRow) -> (i32, Option<WorkflowListRolloutView>) {
    if row.rollout_status.is_empty() || row.rollout_canary_version != row.current_version {
        return (row.current_version, None);
    }
    let (production, share) = match row.rollout_status.as_str() {
        "promoted" => (row.rollout_canary_version, 100),
        "active" => (row.rollout_baseline_version, row.rollout_traffic_percent),
        _ => (row.rollout_baseline_version, 0),
    };
    (
        production,
        Some(WorkflowListRolloutView {
            status: row.rollout_status.clone(),
            traffic_percent: share,
        }),
    )
}
