use std::collections::{HashMap, HashSet};

use axum::body::Body;
use axum::extract::{Extension, Path, State};
use axum::http::{HeaderMap, Method, Response, StatusCode, Uri};
use chrono::{DateTime, SecondsFormat, Utc};
use janusly_core::orgconfig::{
    APPROVALS_REQUIRE_SECOND_PERSON_KEY, TOOL_APPROVAL_POLICY_KEY, json_number,
    parse_tool_approval_policy,
};
use janusly_core::rbac::{Mode, Role};
use janusly_core::runmap::{
    ACTOR_AGENT, ACTOR_PERSON, ActorNames, DENIED_ERROR_PATH, DENIED_RUN_FAILS, InboxEntry,
    JANUSLY_AI_ACTOR_ID, MAX_ACTIVITY_ENTRIES, MAX_LANE_EVENTS, MAX_PRIOR_STEPS,
    RUN_ACTIVITY_ASK_ANSWER, RUN_ACTIVITY_MCP_CALL, TOOL_APPROVAL_ON_TIMEOUT, accountable_for,
    actor_kind_of, approval_tool_name, barring_requesters, by_deadline, can_decide,
    excluded_for_policy, form_resumable, holds_write_lease, is_barred_requester, is_live_status,
    is_stuck, lane_step, parse_absolute_instant, parse_day_start, step_timeout,
    tool_call_write_side, write_lease_view,
};
use janusly_core::wire::format_rfc3339_nano;
use janusly_db::org_admin::{self as db_org, OrgMemberListRow};
use janusly_db::publish_requests as db_pub;
use janusly_db::runmap::{self as db_rm, RunMapNodeRow, RunNodeCostRow};
use janusly_db::runs as db_runs;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sqlx::PgPool;

use crate::auth::{AuthContext, AuthResolver, RouteGate};
use crate::response::{OpResult, write_unversioned, write_versioned};
use crate::routes::{agent_creator_excluded, authenticate_and_gate, query_first, query_pairs};
use crate::{AppState, RequestId};

const RUNS_READ_GATE: RouteGate = RouteGate {
    role: Some(Role::Viewer),
    permission: Some("runs.read"),
};
const INBOX_GATE: RouteGate = RouteGate {
    role: Some(Role::Viewer),
    permission: None,
};

/* ----------------------------- shared helpers ----------------------------- */

fn is_person_mode(mode: Mode) -> bool {
    matches!(
        mode,
        Mode::JanuslySession | Mode::Supabase | Mode::DevHeaders
    )
}

async fn grant(auth: &AuthResolver, ctx: &AuthContext) -> (HashSet<String>, bool) {
    let Ok(Some(role)) = auth
        .resolve_role_from_membership(&ctx.org_id, &ctx.membership_role, ctx.mode)
        .await
    else {
        return (HashSet::new(), false);
    };
    let Ok(permissions) = auth.effective_permissions(&ctx.org_id, Some(&role)).await else {
        return (HashSet::new(), false);
    };
    let decider = is_person_mode(ctx.mode) && role.inherits_from.rank() >= Role::Editor.rank();
    (permissions, decider)
}

pub(crate) async fn load_approvals_require_second_person(pool: &PgPool, org_id: &str) -> bool {
    match db_org::get_org_config_value(pool, org_id, APPROVALS_REQUIRE_SECOND_PERSON_KEY).await {
        Ok(None) => false,
        Ok(Some(raw)) => serde_json::from_str::<bool>(raw.0.get()).unwrap_or(true),
        Err(_) => true,
    }
}

async fn load_tool_approval_policy(pool: &PgPool, org_id: &str) -> Result<HashSet<String>, ()> {
    match db_org::get_org_config_value(pool, org_id, TOOL_APPROVAL_POLICY_KEY).await {
        Ok(None) => Ok(HashSet::new()),
        Ok(Some(raw)) => {
            let text: String = serde_json::from_str(raw.0.get()).map_err(|_| ())?;
            parse_tool_approval_policy(&text).map_err(|_| ())
        }
        Err(_) => Err(()),
    }
}

async fn load_actor_names(
    pool: &PgPool,
    org_id: &str,
    permissions: &HashSet<String>,
    ids: &[String],
) -> Result<ActorNames, sqlx::Error> {
    let mut out = ActorNames::default();
    let mut sorted: Vec<String> = ids.to_vec();
    sorted.sort();
    sorted.dedup();

    let mut clients = Vec::new();
    let mut people = Vec::new();
    for id in sorted {
        match actor_kind_of(&id) {
            ACTOR_AGENT => {
                if let Some(cid) = id.strip_prefix("agent:") {
                    clients.push(cid.to_owned());
                }
            }
            ACTOR_PERSON => people.push(id),
            _ => {}
        }
    }
    if !people.is_empty() && permissions.contains("members.read") {
        for row in db_rm::list_member_emails(pool, org_id, &people).await? {
            out.members.insert(row.user_id, row.email);
        }
    }
    if !clients.is_empty() && permissions.contains("agents.read") {
        for row in db_rm::list_agent_client_names(pool, org_id, &clients).await? {
            out.agents.insert(row.id, row.name);
        }
    }
    Ok(out)
}

async fn load_creators_of(
    pool: &PgPool,
    org_id: &str,
    actor_ids: &[String],
) -> Result<HashMap<String, String>, sqlx::Error> {
    let mut client_set = HashSet::new();
    for id in actor_ids {
        if let Some(cid) = id.strip_prefix("agent:") {
            client_set.insert(cid.to_owned());
        }
    }
    let mut creators = HashMap::new();
    if client_set.is_empty() {
        return Ok(creators);
    }
    let ids: Vec<String> = client_set.into_iter().collect();
    for row in db_rm::list_agent_client_creators(pool, org_id, &ids).await? {
        creators.insert(format!("agent:{}", row.id), row.created_by);
    }
    Ok(creators)
}

/// Members who may decide a tool approval, and whether the organization has any.
pub(crate) async fn tool_approval_deciders(
    auth: &AuthResolver,
    org_id: &str,
) -> Result<(Vec<OrgMemberListRow>, bool), sqlx::Error> {
    let members = db_org::list_org_members(auth.pool(), org_id).await?;
    if members.is_empty() {
        return Ok((Vec::new(), false));
    }
    let mut can_decide_role: HashMap<String, bool> = HashMap::new();
    let mut deciders = Vec::new();
    for member in members {
        let allowed = if let Some(&cached) = can_decide_role.get(&member.role) {
            cached
        } else {
            let mut ok = false;
            if let Some(resolved) = auth
                .resolve_role_from_membership(org_id, &member.role, Mode::Supabase)
                .await?
                && resolved.inherits_from.rank() >= Role::Editor.rank()
            {
                let perms = auth.effective_permissions(org_id, Some(&resolved)).await?;
                ok = perms.contains("runs.start");
            }
            can_decide_role.insert(member.role.clone(), ok);
            ok
        };
        if allowed {
            deciders.push(member);
        }
    }
    Ok((deciders, true))
}

pub(crate) fn exclude_requesters<'a>(
    deciders: &'a [OrgMemberListRow],
    requesters: &[String],
    require_second_person: bool,
) -> Vec<&'a OrgMemberListRow> {
    if !require_second_person {
        return deciders.iter().collect();
    }
    deciders
        .iter()
        .filter(|m| !is_barred_requester(requesters, &m.user_id))
        .collect()
}

fn optional_str(s: &str) -> Value {
    if s.is_empty() {
        Value::Null
    } else {
        Value::String(s.to_owned())
    }
}

fn first_non_empty<'a>(values: &[&'a str]) -> &'a str {
    values.iter().copied().find(|s| !s.is_empty()).unwrap_or("")
}

/* ----------------------------- GET /[v1/]runs/{runId}/map ----------------------------- */

#[derive(Deserialize)]
struct SnapshotEnvelope {
    #[serde(default)]
    workflow: SnapshotWorkflow,
}

#[derive(Default, Deserialize)]
struct SnapshotWorkflow {
    #[serde(default)]
    nodes: Vec<SnapshotNode>,
    #[serde(default)]
    edges: Vec<SnapshotEdge>,
}

#[derive(Deserialize)]
struct SnapshotNode {
    #[serde(default)]
    id: String,
    #[serde(default, rename = "type")]
    node_type: String,
    #[serde(default)]
    label: String,
    #[serde(default)]
    config: Option<Map<String, Value>>,
}

#[derive(Deserialize)]
struct SnapshotEdge {
    #[serde(default)]
    from: String,
    #[serde(default, rename = "onError")]
    on_error: bool,
}

#[derive(Default, Deserialize)]
struct NodeStateSnapshot {
    #[serde(default)]
    waiting: Option<Map<String, Value>>,
    #[serde(default)]
    subworkflow: NodeSubworkflowSnapshot,
}

#[derive(Default, Deserialize)]
struct NodeSubworkflowSnapshot {
    #[serde(default, rename = "childRunId")]
    child_run_id: String,
}

#[allow(clippy::too_many_arguments)]
fn build_node_view(
    node: &RunMapNodeRow,
    node_type: &str,
    cost: Option<&RunNodeCostRow>,
    typical: &HashMap<String, f64>,
    permissions: &HashSet<String>,
    requesters: Option<&[String]>,
    viewer: &str,
    require_second_person: bool,
    now: DateTime<Utc>,
) -> (Map<String, Value>, String) {
    let state: NodeStateSnapshot = node
        .state_json
        .as_ref()
        .and_then(|j| serde_json::from_str(j.0.get()).ok())
        .unwrap_or_default();

    let finished_at = if is_live_status(&node.status) {
        None
    } else {
        node.finished_at
    };

    let mut elapsed_ms: Value = Value::Null;
    let mut stuck = false;
    if let Some(started) = node.started_at {
        let end = finished_at.unwrap_or(now);
        let ms = (end - started).num_milliseconds();
        elapsed_ms = json!(ms);
        if node.status == "running" {
            stuck = is_stuck(ms, typical.get(&node.node_id).copied());
        }
    }

    let mut waiting_kind = String::new();
    let mut needs_you = false;
    if node.status == "waiting"
        && let Some(ref waiting) = state.waiting
        && let Some(kind) = waiting.get("kind").and_then(Value::as_str)
        && !kind.is_empty()
    {
        waiting_kind = kind.to_owned();
        needs_you = can_decide(kind, permissions, requesters, viewer, require_second_person)
            && form_resumable(kind, waiting, now);
    }

    let child_run_id = state
        .waiting
        .as_ref()
        .and_then(|w| w.get("childRunId"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            (!state.subworkflow.child_run_id.is_empty())
                .then_some(state.subworkflow.child_run_id.as_str())
        })
        .or_else(|| {
            (!node.failed_child_run_id.is_empty()).then_some(node.failed_child_run_id.as_str())
        });

    let cost_usd = cost.map(|c| c.cost_usd).unwrap_or(0.0);
    let tokens = cost.map(|c| c.tokens).unwrap_or(0);

    let mut view = Map::new();
    view.insert("attempts".to_owned(), json!(node.attempts));
    view.insert(
        "childRunId".to_owned(),
        child_run_id
            .map(|s| Value::String(s.to_owned()))
            .unwrap_or(Value::Null),
    );
    view.insert("costUsd".to_owned(), json_number(cost_usd));
    view.insert("elapsedMs".to_owned(), elapsed_ms);
    view.insert(
        "finishedAt".to_owned(),
        finished_at
            .map(|t| Value::String(format_rfc3339_nano(t)))
            .unwrap_or(Value::Null),
    );
    view.insert("needsYou".to_owned(), json!(needs_you));
    view.insert("nodeId".to_owned(), json!(node.node_id));
    view.insert(
        "startedAt".to_owned(),
        node.started_at
            .map(|t| Value::String(format_rfc3339_nano(t)))
            .unwrap_or(Value::Null),
    );
    view.insert("status".to_owned(), json!(node.status));
    view.insert("stuck".to_owned(), json!(stuck));
    view.insert("tokens".to_owned(), json!(tokens));
    view.insert("type".to_owned(), json!(node_type));
    view.insert(
        "waitingKind".to_owned(),
        if waiting_kind.is_empty() {
            Value::Null
        } else {
            Value::String(waiting_kind.clone())
        },
    );
    (view, waiting_kind)
}

async fn run_map_core(state: &AppState, ctx: &AuthContext, run_id: &str) -> OpResult {
    let Some(auth) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    let pool = auth.pool();

    let run = match db_runs::get_run(pool, run_id, &ctx.org_id).await {
        Ok(Some(r)) => r,
        Ok(None) => {
            return OpResult::error(
                StatusCode::NOT_FOUND,
                "run_not_found",
                "run not found",
                None,
            );
        }
        Err(_) => return OpResult::internal_error(),
    };

    let snapshot: SnapshotEnvelope = run
        .input_json
        .as_ref()
        .and_then(|j| serde_json::from_str(j.0.get()).ok())
        .unwrap_or(SnapshotEnvelope {
            workflow: SnapshotWorkflow::default(),
        });

    let mut types: HashMap<String, String> = HashMap::new();
    let mut write_steps: HashMap<String, String> = HashMap::new();
    for node in &snapshot.workflow.nodes {
        types.insert(node.id.clone(), node.node_type.clone());
        if holds_write_lease(&node.node_type, node.config.as_ref()) {
            write_steps.insert(
                node.id.clone(),
                approval_tool_name(&node.node_type, node.config.as_ref()),
            );
        }
    }

    let Ok(nodes) = db_rm::list_run_map_nodes(pool, &ctx.org_id, run_id).await else {
        return OpResult::internal_error();
    };
    let Ok(costs) = db_rm::list_run_node_costs(pool, &ctx.org_id, run_id).await else {
        return OpResult::internal_error();
    };
    let mut cost_by_node: HashMap<String, RunNodeCostRow> = HashMap::new();
    let mut total_cost = 0.0_f64;
    let mut total_tokens = 0_i64;
    for cost in costs {
        total_cost += cost.cost_usd;
        total_tokens += cost.tokens;
        cost_by_node.insert(cost.node_id.clone(), cost);
    }

    // Typical durations for running nodes
    let mut typical: HashMap<String, f64> = HashMap::new();
    let running_ids: Vec<String> = nodes
        .iter()
        .filter(|n| n.status == "running")
        .map(|n| n.node_id.clone())
        .collect();
    if !running_ids.is_empty()
        && let Ok(Some(wf_row)) = db_rm::get_run_workflow_for_org(pool, &ctx.org_id, run_id).await
        && !wf_row.workflow_id.is_empty()
        && let Ok(rows) = db_rm::list_run_node_typical_durations(
            pool,
            &ctx.org_id,
            &wf_row.workflow_id,
            run_id,
            &running_ids,
        )
        .await
    {
        for row in rows {
            typical.insert(row.node_id, row.median_ms);
        }
    }

    let (granted, decider) = grant(auth, ctx).await;
    let permissions = if decider && run.status == "running" && run.replay_mode.is_none() {
        granted.clone()
    } else {
        HashSet::new()
    };

    let Ok(pending) = db_rm::list_pending_tool_approval_requesters(pool, &ctx.org_id, run_id).await
    else {
        return OpResult::internal_error();
    };
    let approval_second_person = load_approvals_require_second_person(pool, &ctx.org_id).await;

    let mut requesters: HashMap<String, Vec<String>> = HashMap::new();
    let mut deciders_count: HashMap<String, Option<i32>> = HashMap::new();
    let (members, members_known) = if !pending.is_empty() {
        tool_approval_deciders(auth, &ctx.org_id)
            .await
            .unwrap_or((Vec::new(), false))
    } else {
        (Vec::new(), false)
    };
    for row in pending {
        let count = if members_known {
            Some(
                exclude_requesters(&members, &row.requester_ids, approval_second_person).len()
                    as i32,
            )
        } else {
            row.eligible_approvers
        };
        deciders_count.insert(row.node_id.clone(), count);
        requesters.insert(row.node_id, row.requester_ids);
    }

    let mut attempts: HashMap<String, i32> = HashMap::new();
    let mut policy: HashSet<String> = HashSet::new();
    if !write_steps.is_empty() {
        let Ok(loaded_policy) = load_tool_approval_policy(pool, &ctx.org_id).await else {
            return OpResult::internal_error();
        };
        policy = loaded_policy;
        let Ok(spent) = db_rm::list_run_write_attempts(pool, &ctx.org_id, run_id).await else {
            return OpResult::internal_error();
        };
        for row in spent {
            attempts.insert(row.node_id, row.attempts);
        }
    }

    let now = Utc::now();
    let mut views = Vec::with_capacity(nodes.len());
    for node in &nodes {
        let ntype = types.get(&node.node_id).map(String::as_str).unwrap_or("");
        let (mut view, waiting_kind) = build_node_view(
            node,
            ntype,
            cost_by_node.get(&node.node_id),
            &typical,
            &permissions,
            requesters.get(&node.node_id).map(Vec::as_slice),
            &ctx.user_id,
            approval_second_person,
            now,
        );
        let (holds, listed) = match write_steps.get(&node.node_id) {
            Some(tool) => (true, policy.contains(tool)),
            None => (false, false),
        };
        let used = attempts.get(&node.node_id).copied().unwrap_or(0);
        let dec = deciders_count.get(&node.node_id).copied().flatten();
        view.insert(
            "writeLease".to_owned(),
            write_lease_view(holds, listed, &node.status, &waiting_kind, used, dec),
        );
        views.push(Value::Object(view));
    }

    // Lanes
    let Ok(agent_events) =
        db_rm::list_run_agent_events(pool, &ctx.org_id, run_id, (MAX_LANE_EVENTS + 1) as i32).await
    else {
        return OpResult::internal_error();
    };
    let mut by_node: HashMap<String, Vec<Value>> = HashMap::new();
    let mut order: Vec<String> = Vec::new();
    for ev in agent_events {
        if !by_node.contains_key(&ev.node_id) {
            order.push(ev.node_id.clone());
        }
        let step = lane_step(
            &ev.event_type,
            ev.created_at,
            ev.payload.as_ref().map(|j| j.0.get()),
        );
        by_node.entry(ev.node_id).or_default().push(step);
    }
    let mut lanes = Vec::with_capacity(order.len());
    for node_id in order {
        let mut steps = by_node.remove(&node_id).unwrap_or_default();
        let truncated = steps.len() > MAX_LANE_EVENTS;
        if truncated {
            steps = steps.split_off(steps.len() - MAX_LANE_EVENTS);
        }
        let kind = types.get(&node_id).map(String::as_str).unwrap_or("");
        lanes.push(json!({
            "kind": kind,
            "nodeId": node_id,
            "steps": steps,
            "truncated": truncated,
        }));
    }

    // Linked agent sessions (only with agents.read)
    let mut sessions = Vec::new();
    if granted.contains("agents.read") {
        let Ok(linked) = db_rm::list_agent_sessions_for_run(pool, &ctx.org_id, run_id).await else {
            return OpResult::internal_error();
        };
        for s in linked {
            sessions.push(json!({
                "agentClientName": s.agent_client_name,
                "id": s.id,
                "runtime": s.runtime,
            }));
        }
    }

    let Ok(Some(origin)) = db_rm::get_run_origin(pool, &ctx.org_id, run_id).await else {
        return OpResult::internal_error();
    };
    let Ok(names) = load_actor_names(
        pool,
        &ctx.org_id,
        &granted,
        &[origin.started_by.clone(), origin.version_saved_by.clone()],
    )
    .await
    else {
        return OpResult::internal_error();
    };

    let version: Value = if origin.version > 0 {
        let saved_by = if !origin.version_saved_by.is_empty() {
            names.actor(&origin.version_saved_by)
        } else {
            Value::Null
        };
        json!({ "number": origin.version, "savedBy": saved_by })
    } else {
        Value::Null
    };

    OpResult::ok(&json!({
        "lanes": lanes,
        "nodes": views,
        "requireSecondPerson": approval_second_person,
        "run": {
            "id": run.id,
            "parentRunId": run.parent_run_id.filter(|s| !s.is_empty()),
            "startedBy": names.run_event_actor(&origin.started_by),
            "status": run.status,
            "triggerKind": optional_str(&origin.trigger_kind),
            "version": version,
            "workflowVersionId": run.workflow_version_id,
        },
        "sessions": sessions,
        "totals": {
            "costUsd": json_number(total_cost),
            "tokens": total_tokens,
        },
    }))
}

pub async fn get_run_map_unversioned(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    Path(run_id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(
        &state,
        &method,
        &uri,
        &headers,
        &request_id.0,
        RUNS_READ_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    write_unversioned(run_map_core(&state, &ctx, &run_id).await)
}

pub async fn get_run_map_v1(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    Path(run_id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(
        &state,
        &method,
        &uri,
        &headers,
        &request_id.0,
        RUNS_READ_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    write_versioned(&request_id.0, run_map_core(&state, &ctx, &run_id).await)
}

/* ------------------------- GET /[v1/]runs/{runId}/activity ------------------------- */

#[derive(Default, Deserialize)]
struct ActivityMeta {
    #[serde(default)]
    write: bool,
    #[serde(default)]
    allowed: bool,
    #[serde(default)]
    mode: String,
}

async fn run_activity_core(state: &AppState, ctx: &AuthContext, run_id: &str) -> OpResult {
    let Some(auth) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    let pool = auth.pool();

    match db_rm::get_run_workflow_for_org(pool, &ctx.org_id, run_id).await {
        Ok(Some(_)) => {}
        Ok(None) => {
            return OpResult::error(
                StatusCode::NOT_FOUND,
                "run_not_found",
                "run not found",
                None,
            );
        }
        Err(_) => return OpResult::internal_error(),
    }

    let (permissions, _) = grant(auth, ctx).await;
    let Ok(mut rows) = db_rm::list_run_activity(
        pool,
        permissions.contains("agents.read"),
        &ctx.org_id,
        run_id,
        (MAX_ACTIVITY_ENTRIES + 1) as i32,
    )
    .await
    else {
        return OpResult::internal_error();
    };

    let truncated = rows.len() > MAX_ACTIVITY_ENTRIES;
    if truncated {
        rows.truncate(MAX_ACTIVITY_ENTRIES);
    }
    if rows.is_empty() {
        return OpResult::ok(&json!({ "entries": [], "truncated": false }));
    }

    let ids: Vec<String> = rows.iter().map(|r| r.user_id.clone()).collect();
    let Ok(names) = load_actor_names(pool, &ctx.org_id, &permissions, &ids).await else {
        return OpResult::internal_error();
    };

    let entries: Vec<Value> = rows
        .iter()
        .map(|row| {
            let meta: ActivityMeta = row
                .metadata
                .as_ref()
                .and_then(|j| serde_json::from_str(j.0.get()).ok())
                .unwrap_or_default();
            let at = row
                .created_at
                .map(|t| Value::String(format_rfc3339_nano(t)))
                .unwrap_or(Value::Null);
            if row.action == "ai.run.explained" {
                json!({
                    "actor": names.run_event_actor(JANUSLY_AI_ACTOR_ID),
                    "allowed": Value::Null,
                    "askedBy": names.actor(&row.user_id),
                    "at": at,
                    "id": row.id,
                    "kind": RUN_ACTIVITY_ASK_ANSWER,
                    "mode": optional_str(&meta.mode),
                    "tool": Value::Null,
                    "write": Value::Null,
                })
            } else {
                json!({
                    "actor": names.actor(&row.user_id),
                    "allowed": meta.allowed,
                    "askedBy": Value::Null,
                    "at": at,
                    "id": row.id,
                    "kind": RUN_ACTIVITY_MCP_CALL,
                    "mode": Value::Null,
                    "tool": optional_str(&row.target_id),
                    "write": meta.write,
                })
            }
        })
        .collect();

    OpResult::ok(&json!({ "entries": entries, "truncated": truncated }))
}

pub async fn get_run_activity_unversioned(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    Path(run_id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(
        &state,
        &method,
        &uri,
        &headers,
        &request_id.0,
        RUNS_READ_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    write_unversioned(run_activity_core(&state, &ctx, &run_id).await)
}

pub async fn get_run_activity_v1(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    Path(run_id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(
        &state,
        &method,
        &uri,
        &headers,
        &request_id.0,
        RUNS_READ_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    write_versioned(
        &request_id.0,
        run_activity_core(&state, &ctx, &run_id).await,
    )
}

/* ---------------------------- GET /[v1/]needs-you ---------------------------- */

async fn needs_you_core(state: &AppState, ctx: &AuthContext, uri: &Uri) -> OpResult {
    let Some(auth) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    let pool = auth.pool();
    let now = Utc::now();

    let pairs = query_pairs(uri);
    let Some(since) = parse_day_start(query_first(&pairs, "dayStart"), now) else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_day_start",
            "dayStart must be an RFC 3339 time within the last 48 hours",
            None,
        );
    };

    let (granted, decider) = grant(auth, ctx).await;
    let permissions = if decider { granted } else { HashSet::new() };

    let second_person =
        if permissions.contains("workflows.write") || permissions.contains("agents.write") {
            agent_creator_excluded(pool, &ctx.org_id).await
        } else {
            false
        };
    let approval_second_person =
        if permissions.contains("runs.start") || permissions.contains("recovery.write") {
            load_approvals_require_second_person(pool, &ctx.org_id).await
        } else {
            false
        };

    let mut entries: Vec<InboxEntry> = Vec::new();

    // 1. Run decisions (tool approvals + waiting person steps)
    if permissions.contains("runs.start") && permissions.contains("runs.read") {
        let exclude = if approval_second_person {
            barring_requesters(&ctx.user_id)
        } else {
            Vec::new()
        };
        let Ok(approvals) =
            db_rm::list_pending_tool_approvals_for_org(pool, &ctx.org_id, &exclude).await
        else {
            return OpResult::internal_error();
        };
        for row in approvals {
            let mut fields = Map::new();
            fields.insert("kind".to_owned(), json!("tool_approval"));
            fields.insert("id".to_owned(), json!(row.id));
            fields.insert("runId".to_owned(), json!(row.run_id));
            fields.insert("nodeId".to_owned(), json!(row.node_id));
            fields.insert("workflowId".to_owned(), json!(row.workflow_id));
            fields.insert("tool".to_owned(), json!(row.tool));
            entries.push(InboxEntry {
                fields,
                title: first_non_empty(&[&row.step_label, &row.tool]).to_owned(),
                workflow_name: row.workflow_name,
                requester: first_non_empty(&[&row.service_principal, &row.started_by]).to_owned(),
                since: Some(row.created_at),
                expires_at: Some(row.expires_at),
                on_timeout: TOOL_APPROVAL_ON_TIMEOUT.to_owned(),
                asked_by: String::new(),
                assignee: String::new(),
            });
        }

        let Ok(steps) = db_rm::list_waiting_person_steps_for_org(pool, &ctx.org_id).await else {
            return OpResult::internal_error();
        };
        for row in steps {
            let mut fields = Map::new();
            fields.insert("kind".to_owned(), json!(row.kind));
            fields.insert("runId".to_owned(), json!(row.run_id));
            fields.insert("nodeId".to_owned(), json!(row.node_id));
            fields.insert("workflowId".to_owned(), json!(row.workflow_id));
            let deadline = parse_absolute_instant(&row.deadline_at);
            let on_timeout = if deadline.is_some() {
                step_timeout(&row.kind, &row.on_timeout).to_owned()
            } else {
                String::new()
            };
            entries.push(InboxEntry {
                fields,
                title: first_non_empty(&[&row.waiting_title, &row.step_label, &row.node_id])
                    .to_owned(),
                workflow_name: row.workflow_name,
                requester: first_non_empty(&[&row.service_principal, &row.started_by]).to_owned(),
                since: row.started_at,
                expires_at: deadline,
                on_timeout,
                asked_by: String::new(),
                assignee: String::new(),
            });
        }
    }

    // 2. Publish decisions
    if permissions.contains("workflows.write") {
        let Ok(requests) = db_pub::list_publish_requests(pool, &ctx.org_id, Some("pending")).await
        else {
            return OpResult::internal_error();
        };
        let creators = if second_person {
            let drafters: Vec<String> = requests.iter().map(|r| r.drafted_by.clone()).collect();
            load_creators_of(pool, &ctx.org_id, &drafters)
                .await
                .unwrap_or_default()
        } else {
            HashMap::new()
        };
        let open: Vec<_> = requests
            .into_iter()
            .filter(|row| {
                row.requested_by != ctx.user_id
                    && now < row.expires_at
                    && (!second_person
                        || !accountable_for(
                            &ctx.user_id,
                            &row.on_behalf_of,
                            &row.drafted_by,
                            &creators,
                        ))
            })
            .collect();
        if !open.is_empty() {
            let ids: Vec<String> = open.iter().map(|r| r.id.clone()).collect();
            let Ok(name_rows) = db_rm::list_publish_request_names(pool, &ctx.org_id, &ids).await
            else {
                return OpResult::internal_error();
            };
            let wf_names: HashMap<String, String> =
                name_rows.into_iter().map(|r| (r.id, r.name)).collect();
            for row in open {
                let wf_name = wf_names.get(&row.id).cloned().unwrap_or_default();
                let mut fields = Map::new();
                fields.insert("kind".to_owned(), json!("publish_request"));
                fields.insert("id".to_owned(), json!(row.id));
                fields.insert("workflowId".to_owned(), json!(row.workflow_id));
                fields.insert("reasons".to_owned(), json!(row.reasons));
                fields.insert("requestedBy".to_owned(), json!(row.requested_by));
                entries.push(InboxEntry {
                    fields,
                    title: first_non_empty(&[&wf_name, &row.workflow_id]).to_owned(),
                    workflow_name: wf_name,
                    requester: row.requested_by,
                    since: Some(row.created_at),
                    expires_at: Some(row.expires_at),
                    on_timeout: "expire".to_owned(),
                    asked_by: String::new(),
                    assignee: String::new(),
                });
            }
        }
    }

    // 3. Agent gate decisions
    if permissions.contains("agents.write") && permissions.contains("agents.read") {
        let exclude = second_person.then_some(ctx.user_id.as_str());
        let Ok(gates) =
            db_rm::list_pending_agent_gates_for_org(pool, &ctx.org_id, now, exclude).await
        else {
            return OpResult::internal_error();
        };
        for gate in gates {
            let mut fields = Map::new();
            fields.insert("kind".to_owned(), json!("agent_gate"));
            fields.insert("id".to_owned(), json!(gate.id));
            fields.insert("sessionId".to_owned(), json!(gate.session_id));
            fields.insert("tool".to_owned(), json!(gate.tool));
            fields.insert("agentClientName".to_owned(), json!(gate.agent_client_name));
            fields.insert("assignee".to_owned(), Value::Null);
            entries.push(InboxEntry {
                fields,
                title: gate.tool,
                workflow_name: String::new(),
                requester: format!("agent:{}", gate.agent_client_id),
                since: Some(gate.created_at),
                expires_at: Some(gate.expires_at),
                on_timeout: "expire".to_owned(),
                asked_by: String::new(),
                assignee: gate.assignee.unwrap_or_default(),
            });
        }
    }

    // 4. Recovery patch decisions
    if permissions.contains("recovery.write")
        && permissions.contains("recovery.read")
        && permissions.contains("runs.read")
    {
        let Ok(cases) = db_rm::list_recovery_patches_awaiting_approval(pool, &ctx.org_id).await
        else {
            return OpResult::internal_error();
        };
        let mut actors = Vec::with_capacity(cases.len() * 2);
        for row in &cases {
            actors.push(row.candidate_actor_id.clone());
            actors.push(row.validation_actor_id.clone());
        }
        let Ok(creators) = load_creators_of(pool, &ctx.org_id, &actors).await else {
            return OpResult::internal_error();
        };
        for row in cases {
            if approval_second_person
                && (creators.get(&row.candidate_actor_id).map(String::as_str)
                    == Some(ctx.user_id.as_str())
                    || creators.get(&row.validation_actor_id).map(String::as_str)
                        == Some(ctx.user_id.as_str()))
            {
                continue;
            }
            let requester = if row.candidate_actor_kind == "system" {
                String::new()
            } else {
                row.candidate_actor_id
            };
            let mut fields = Map::new();
            fields.insert("kind".to_owned(), json!("recovery_patch"));
            fields.insert("id".to_owned(), json!(row.id));
            fields.insert("runId".to_owned(), json!(row.run_id));
            fields.insert("nodeId".to_owned(), json!(row.source_node_id));
            fields.insert("workflowId".to_owned(), optional_str(&row.workflow_id));
            entries.push(InboxEntry {
                fields,
                title: first_non_empty(&[&row.step_label, &row.source_node_id]).to_owned(),
                workflow_name: row.workflow_name,
                requester,
                since: Some(row.updated_at),
                expires_at: None,
                on_timeout: String::new(),
                asked_by: String::new(),
                assignee: String::new(),
            });
        }
    }

    // 5. Handoff decisions
    if permissions.contains("ai.write") {
        let Ok(handoffs) = db_rm::list_open_handoffs_for_org(pool, &ctx.org_id).await else {
            return OpResult::internal_error();
        };
        for row in handoffs {
            let mut fields = Map::new();
            fields.insert("kind".to_owned(), json!("handoff"));
            fields.insert("id".to_owned(), json!(row.id));
            fields.insert("handoffKind".to_owned(), json!(row.kind));
            fields.insert(
                "workflowId".to_owned(),
                optional_str(row.workflow_id.as_deref().unwrap_or("")),
            );
            entries.push(InboxEntry {
                fields,
                title: row.question,
                workflow_name: row.draft_name.unwrap_or_default(),
                requester: row.from_actor,
                since: Some(row.created_at),
                expires_at: None,
                on_timeout: String::new(),
                asked_by: row.requested_by,
                assignee: String::new(),
            });
        }
    }

    let mut actor_ids = Vec::with_capacity(entries.len() * 3);
    for e in &entries {
        actor_ids.push(e.requester.clone());
        actor_ids.push(e.asked_by.clone());
        actor_ids.push(e.assignee.clone());
    }
    let Ok(names) = load_actor_names(pool, &ctx.org_id, &permissions, &actor_ids).await else {
        return OpResult::internal_error();
    };

    entries.sort_by(by_deadline);
    let items: Vec<Value> = entries.into_iter().map(|e| e.render(&names)).collect();

    let Ok(decided) = db_rm::count_decisions_since(pool, &ctx.org_id, &ctx.user_id, since).await
    else {
        return OpResult::internal_error();
    };

    OpResult::ok(&json!({
        "decidedToday": {
            "byOthers": decided.by_others,
            "byYou": decided.by_you,
            "since": since.to_rfc3339_opts(SecondsFormat::Secs, true),
        },
        "items": items,
    }))
}

pub async fn get_needs_you_unversioned(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &request_id.0, INBOX_GATE)
            .await
        {
            Ok(ctx) => ctx,
            Err(resp) => return resp,
        };
    write_unversioned(needs_you_core(&state, &ctx, &uri).await)
}

pub async fn get_needs_you_v1(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &request_id.0, INBOX_GATE)
            .await
        {
            Ok(ctx) => ctx,
            Err(resp) => return resp,
        };
    write_versioned(&request_id.0, needs_you_core(&state, &ctx, &uri).await)
}

/* ---------------- GET /[v1/]needs-you/tool-approvals/{approvalId} ---------------- */

#[derive(Default, Deserialize)]
struct ApprovalParamsSnapshot {
    #[serde(default)]
    values: Value,
    #[serde(default)]
    masked: Vec<String>,
}

async fn tool_approval_decision_core(
    state: &AppState,
    ctx: &AuthContext,
    approval_id: &str,
) -> OpResult {
    let Some(auth) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    let pool = auth.pool();

    let row = match db_rm::get_tool_approval_decision(pool, &ctx.org_id, approval_id).await {
        Ok(Some(r)) => r,
        Ok(None) => {
            return OpResult::error(
                StatusCode::NOT_FOUND,
                "tool_approval_not_found",
                "Tool approval not found",
                None,
            );
        }
        Err(_) => return OpResult::internal_error(),
    };

    let workflow: SnapshotWorkflow = row
        .workflow
        .as_ref()
        .and_then(|j| serde_json::from_str(j.0.get()).ok())
        .unwrap_or_default();

    let params: ApprovalParamsSnapshot = row
        .params_json
        .as_ref()
        .and_then(|j| serde_json::from_str(j.0.get()).ok())
        .unwrap_or_default();

    let now = Utc::now();
    let status = if row.status == "pending" && now >= row.expires_at {
        "expired"
    } else {
        row.status.as_str()
    };

    let require_second_person = load_approvals_require_second_person(pool, &ctx.org_id).await;
    let (permissions, decider) = grant(auth, ctx).await;
    let live = status == "pending"
        && row.consumed_at.is_none()
        && row.waiting
        && row.run_status == "running"
        && !row.replay;
    let can_decide_now = live
        && decider
        && can_decide(
            "tool_approval",
            &permissions,
            Some(&row.requester_ids),
            &ctx.user_id,
            require_second_person,
        );

    let Ok((all_deciders, known)) = tool_approval_deciders(auth, &ctx.org_id).await else {
        return OpResult::internal_error();
    };
    let approvers = if known {
        exclude_requesters(&all_deciders, &row.requester_ids, require_second_person)
    } else {
        Vec::new()
    };

    let Ok(recent) = db_rm::list_earlier_tool_decisions(
        pool,
        &ctx.org_id,
        &row.workflow_id,
        &row.node_id,
        &row.id,
    )
    .await
    else {
        return OpResult::internal_error();
    };

    let mut ids = Vec::new();
    ids.push(row.started_by.clone());
    if let Some(ref d) = row.decided_by {
        ids.push(d.clone());
    }
    ids.extend(row.requester_ids.iter().cloned());
    for member in &approvers {
        ids.push(member.user_id.clone());
    }
    for dec in &recent {
        ids.push(dec.decided_by.clone());
    }

    let Ok(names) = load_actor_names(pool, &ctx.org_id, &permissions, &ids).await else {
        return OpResult::internal_error();
    };

    let approver_views: Value = if known && permissions.contains("members.read") {
        Value::Array(approvers.iter().map(|m| names.actor(&m.user_id)).collect())
    } else {
        Value::Null
    };

    let Ok(creators) = load_creators_of(pool, &ctx.org_id, &row.requester_ids).await else {
        return OpResult::internal_error();
    };

    // Prior steps (DB returns latest-first, reversed to oldest-first)
    let Ok(prior_rows) = db_rm::list_run_steps_finished_before(
        pool,
        &ctx.org_id,
        &row.run_id,
        &row.node_id,
        row.created_at,
        MAX_PRIOR_STEPS,
    )
    .await
    else {
        return OpResult::internal_error();
    };
    let node_by_id: HashMap<&str, &SnapshotNode> =
        workflow.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
    let total_prior = prior_rows.first().map(|r| r.total).unwrap_or(0);
    let prior_steps: Vec<Value> = prior_rows
        .iter()
        .rev()
        .map(|step| {
            let node = node_by_id.get(step.node_id.as_str()).copied();
            let title = node
                .map(|n| n.label.trim())
                .filter(|s| !s.is_empty())
                .unwrap_or(&step.node_id);
            let (tool_name, writes) = match node {
                Some(n) if n.node_type == "http" => (
                    Some("http.request".to_owned()),
                    tool_call_write_side("http.request", n.config.as_ref()),
                ),
                Some(n) if n.node_type == "tool" => {
                    let t = n
                        .config
                        .as_ref()
                        .and_then(|c| c.get("tool"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if t.is_empty() {
                        (None, false)
                    } else {
                        let input = n
                            .config
                            .as_ref()
                            .and_then(|c| c.get("input"))
                            .and_then(Value::as_object);
                        (Some(t.to_owned()), tool_call_write_side(t, input))
                    }
                }
                _ => (None, false),
            };
            json!({
                "finishedAt": step.finished_at.map(format_rfc3339_nano),
                "nodeId": step.node_id,
                "status": step.status,
                "title": title,
                "tool": tool_name,
                "writes": writes,
            })
        })
        .collect();

    let decided_by = row
        .decided_by
        .as_deref()
        .map(|d| names.actor(d))
        .unwrap_or(Value::Null);
    let if_denied = if workflow
        .edges
        .iter()
        .any(|e| e.on_error && e.from == row.node_id)
    {
        DENIED_ERROR_PATH
    } else {
        DENIED_RUN_FAILS
    };

    let (earlier_approved, earlier_denied) = recent
        .first()
        .map(|r| (r.approved, r.denied))
        .unwrap_or((0, 0));
    let earlier_recent: Vec<Value> = recent
        .iter()
        .map(|r| {
            json!({
                "decidedAt": format_rfc3339_nano(r.decided_at),
                "decidedBy": names.actor(&r.decided_by),
                "runId": r.run_id,
                "status": r.status,
            })
        })
        .collect();

    let excluded = excluded_for_policy(
        &row.requester_ids,
        &row.started_by,
        &row.version_saved_by,
        &names,
        &creators,
        require_second_person,
    );

    OpResult::ok(&json!({
        "approval": {
            "createdAt": format_rfc3339_nano(row.created_at),
            "decidedAt": row.decided_at.map(format_rfc3339_nano),
            "decidedBy": decided_by,
            "expiresAt": format_rfc3339_nano(row.expires_at),
            "id": row.id,
            "maskedPaths": params.masked,
            "nodeId": row.node_id,
            "onTimeout": TOOL_APPROVAL_ON_TIMEOUT,
            "params": params.values,
            "paramsDigest": row.params_digest,
            "requester": names.actor(first_non_empty(&[&row.service_principal, &row.started_by])),
            "runId": row.run_id,
            "status": status,
            "title": first_non_empty(&[&row.step_label, &row.tool]),
            "tool": row.tool,
            "workflowId": row.workflow_id,
            "workflowName": optional_str(&row.workflow_name),
        },
        "approvers": approver_views,
        "canDecide": can_decide_now,
        "earlierDecisions": {
            "approved": earlier_approved,
            "denied": earlier_denied,
            "recent": earlier_recent,
        },
        "excluded": excluded,
        "ifDenied": if_denied,
        "priorSteps": {
            "steps": prior_steps,
            "total": total_prior,
        },
    }))
}

pub async fn get_tool_approval_decision_unversioned(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    Path(approval_id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(
        &state,
        &method,
        &uri,
        &headers,
        &request_id.0,
        RUNS_READ_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    write_unversioned(tool_approval_decision_core(&state, &ctx, &approval_id).await)
}

pub async fn get_tool_approval_decision_v1(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    Path(approval_id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(
        &state,
        &method,
        &uri,
        &headers,
        &request_id.0,
        RUNS_READ_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    write_versioned(
        &request_id.0,
        tool_approval_decision_core(&state, &ctx, &approval_id).await,
    )
}
