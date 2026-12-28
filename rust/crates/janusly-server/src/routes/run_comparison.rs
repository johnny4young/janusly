use std::collections::{BTreeSet, HashMap};

use axum::body::Body;
use axum::extract::{Extension, State};
use axum::http::{HeaderMap, Method, Response, StatusCode, Uri};
use janusly_core::orgconfig::json_number;
use janusly_core::rbac::Role;
use janusly_core::wire::{format_millis_utc, raw_or_null};
use janusly_db::runs::{self as db_runs, RunComparisonUsageRow, RunNodeRow, RunRow};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use serde_json::Value;

use crate::auth::RouteGate;
use crate::response::{write_unversioned, OpResult};
use crate::routes::{authenticate_and_gate, query_first, query_pairs};
use crate::{AppState, RequestId};

const RUNS_READ_GATE: RouteGate = RouteGate {
    role: Some(Role::Viewer),
    permission: Some("runs.read"),
};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RunComparisonRunSummary {
    id: String,
    status: String,
    replay_mode: Option<String>,
    parent_run_id: Option<String>,
    created_at: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RunComparisonNodeSide {
    status: String,
    latency_ms: Option<i64>,
    cost_usd: Option<Value>,
    tokens: i64,
    output: Box<RawValue>,
    error_json: Box<RawValue>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RunComparisonNode {
    node_id: String,
    base: RunComparisonNodeSide,
    replay: RunComparisonNodeSide,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RunComparisonView {
    base_run: RunComparisonRunSummary,
    replay_run: RunComparisonRunSummary,
    per_node: Vec<RunComparisonNode>,
}

fn comparison_run_summary(run: &RunRow) -> RunComparisonRunSummary {
    RunComparisonRunSummary {
        id: run.id.clone(),
        status: run.status.clone(),
        replay_mode: run.replay_mode.clone(),
        parent_run_id: run.parent_run_id.clone(),
        created_at: run.created_at.map(format_millis_utc),
    }
}

fn missing_comparison_side() -> RunComparisonNodeSide {
    RunComparisonNodeSide {
        status: "missing".to_owned(),
        latency_ms: None,
        cost_usd: None,
        tokens: 0,
        output: raw_or_null(None),
        error_json: raw_or_null(None),
    }
}

fn comparison_output(status: &str, state: Option<&RawValue>) -> Box<RawValue> {
    if status != "succeeded" {
        return raw_or_null(state.map(ToOwned::to_owned));
    }
    #[derive(Deserialize)]
    struct Projected {
        #[serde(default)]
        output: Option<Box<RawValue>>,
    }
    let Some(raw) = state else {
        return raw_or_null(None);
    };
    match serde_json::from_str::<Projected>(raw.get()) {
        Ok(projected) if projected.output.is_some() => raw_or_null(projected.output),
        _ => raw_or_null(None),
    }
}

fn comparison_node_side(
    node: Option<&RunNodeRow>,
    usage: Option<&RunComparisonUsageRow>,
) -> RunComparisonNodeSide {
    let Some(node) = node else {
        return missing_comparison_side();
    };
    let latency_ms = match (node.started_at, node.finished_at) {
        (Some(start), Some(finish)) => Some((finish - start).num_milliseconds().max(0)),
        _ => None,
    };
    let cost_usd = usage.and_then(|u| u.has_cost.then(|| json_number(u.cost_usd)));
    let tokens = usage.map(|u| u.tokens).unwrap_or(0);
    RunComparisonNodeSide {
        status: node.status.clone(),
        latency_ms,
        cost_usd,
        tokens,
        output: comparison_output(&node.status, node.state_json.as_ref().map(|j| j.0.as_ref())),
        error_json: raw_or_null(node.error_json.as_ref().map(|j| j.0.clone())),
    }
}

pub async fn get_run_comparison(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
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
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };

    let pairs = query_pairs(&uri);
    let base_run_id = query_first(&pairs, "baseRunId").unwrap_or("");
    let replay_run_id = query_first(&pairs, "replayRunId").unwrap_or("");
    if base_run_id.is_empty() || replay_run_id.is_empty() {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "runs_base_and_replay_run_id_required",
            "baseRunId and replayRunId are required",
            None,
        ));
    }

    let base_run = match db_runs::get_run(pool, base_run_id, &ctx.org_id).await {
        Ok(Some(row)) => row,
        Ok(None) => {
            return write_unversioned(OpResult::error(
                StatusCode::NOT_FOUND,
                "runs_compare_run_not_found",
                "Base run not found",
                None,
            ));
        }
        Err(_) => return write_unversioned(OpResult::internal_error()),
    };

    let replay_run = match db_runs::get_run(pool, replay_run_id, &ctx.org_id).await {
        Ok(Some(row)) => row,
        Ok(None) => {
            return write_unversioned(OpResult::error(
                StatusCode::NOT_FOUND,
                "runs_compare_run_not_found",
                "Replay run not found",
                None,
            ));
        }
        Err(_) => return write_unversioned(OpResult::internal_error()),
    };

    let Ok(base_rows) = db_runs::list_run_nodes_for_org(pool, base_run_id, &ctx.org_id).await
    else {
        return write_unversioned(OpResult::internal_error());
    };
    let Ok(replay_rows) = db_runs::list_run_nodes_for_org(pool, replay_run_id, &ctx.org_id).await
    else {
        return write_unversioned(OpResult::internal_error());
    };
    let run_ids = vec![base_run_id.to_owned(), replay_run_id.to_owned()];
    let Ok(usage_rows) = db_runs::list_run_comparison_usage(pool, &ctx.org_id, &run_ids).await
    else {
        return write_unversioned(OpResult::internal_error());
    };

    let mut base_by_node: HashMap<String, RunNodeRow> = HashMap::with_capacity(base_rows.len());
    let mut replay_by_node: HashMap<String, RunNodeRow> = HashMap::with_capacity(replay_rows.len());
    let mut node_ids: BTreeSet<String> = BTreeSet::new();
    for row in base_rows {
        node_ids.insert(row.node_id.clone());
        base_by_node.insert(row.node_id.clone(), row);
    }
    for row in replay_rows {
        node_ids.insert(row.node_id.clone());
        replay_by_node.insert(row.node_id.clone(), row);
    }
    let mut usage_by_node: HashMap<(String, String), RunComparisonUsageRow> =
        HashMap::with_capacity(usage_rows.len());
    for row in usage_rows {
        usage_by_node.insert((row.run_id.clone(), row.node_id.clone()), row);
    }

    let per_node: Vec<RunComparisonNode> = node_ids
        .into_iter()
        .map(|node_id| {
            let base_usage = usage_by_node.get(&(base_run_id.to_owned(), node_id.clone()));
            let replay_usage = usage_by_node.get(&(replay_run_id.to_owned(), node_id.clone()));
            RunComparisonNode {
                base: comparison_node_side(base_by_node.get(&node_id), base_usage),
                replay: comparison_node_side(replay_by_node.get(&node_id), replay_usage),
                node_id,
            }
        })
        .collect();

    let view = RunComparisonView {
        base_run: comparison_run_summary(&base_run),
        replay_run: comparison_run_summary(&replay_run),
        per_node,
    };
    write_unversioned(OpResult::ok(&view))
}
