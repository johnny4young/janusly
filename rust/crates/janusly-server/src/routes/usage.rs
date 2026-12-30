use std::collections::HashMap;

use axum::body::Body;
use axum::extract::{Extension, State};
use axum::http::{HeaderMap, Method, Response, StatusCode, Uri};
use janusly_core::rbac::Role;
use janusly_db::runs as db_runs;
use janusly_db::usage as db_usage;
use serde::Serialize;
use serde_json::Value;

use crate::auth::{AuthContext, RouteGate};
use crate::response::{OpResult, write_unversioned, write_versioned};
use crate::routes::{authenticate_and_gate, query_first, query_pairs};
use crate::{AppState, RequestId};

const RUN_USAGE_ROW_CAP: i32 = 10_000;
const RUNS_READ_GATE: RouteGate = RouteGate {
    role: Some(Role::Viewer),
    permission: Some("runs.read"),
};

#[derive(Serialize)]
struct RunMemoryKind {
    kind: String,
    recalls: i64,
    commits: i64,
    failures: i64,
}

#[derive(Serialize)]
struct LlmUsageSummary {
    #[serde(rename = "cacheCreationInputTokens")]
    cache_creation_input_tokens: i64,
    #[serde(rename = "cachedInputTokens")]
    cached_input_tokens: i64,
    calls: i64,
    #[serde(rename = "inputTokens")]
    input_tokens: i64,
    #[serde(rename = "knownCostUsd")]
    known_cost_usd: f64,
    #[serde(rename = "outputTokens")]
    output_tokens: i64,
    #[serde(rename = "totalTokens")]
    total_tokens: i64,
    #[serde(rename = "unknownCostCalls")]
    unknown_cost_calls: i64,
}

#[derive(Serialize)]
struct MemoryUsageSummary {
    commits: i64,
    failures: i64,
    kinds: Vec<RunMemoryKind>,
    recalls: i64,
}

#[derive(Serialize)]
struct RunUsageView {
    llm: LlmUsageSummary,
    #[serde(rename = "loadedRows")]
    loaded_rows: usize,
    memory: MemoryUsageSummary,
    #[serde(rename = "rowCap")]
    row_cap: i32,
    truncated: bool,
}

pub async fn get_run_usage_v1(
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
    write_versioned(&req_id, run_usage_core(&state, &uri, &ctx).await)
}

pub async fn get_run_usage_unversioned(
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
    write_unversioned(run_usage_core(&state, &uri, &ctx).await)
}

async fn run_usage_core(state: &AppState, uri: &Uri, ctx: &AuthContext) -> OpResult {
    let Some(resolver) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    let pairs = query_pairs(uri);
    let run_id = query_first(&pairs, "runId").unwrap_or("");
    if run_id.is_empty() {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "runs_run_id_required",
            "runId is required",
            None,
        );
    }

    match db_runs::get_run(resolver.pool(), run_id, &ctx.org_id).await {
        Ok(Some(_)) => {}
        Ok(None) => {
            return OpResult::error(StatusCode::FORBIDDEN, "runs_forbidden", "Forbidden", None);
        }
        Err(_) => return OpResult::internal_error(),
    }

    let mut rows = match db_usage::list_run_usage_slice(
        resolver.pool(),
        &ctx.org_id,
        run_id,
        RUN_USAGE_ROW_CAP + 1,
    )
    .await
    {
        Ok(r) => r,
        Err(_) => return OpResult::internal_error(),
    };

    let truncated = rows.len() > RUN_USAGE_ROW_CAP as usize;
    if truncated {
        rows.truncate(RUN_USAGE_ROW_CAP as usize);
    }

    let mut calls = 0i64;
    let mut input_tokens = 0i64;
    let mut output_tokens = 0i64;
    let mut total_tokens = 0i64;
    let mut cached_input = 0i64;
    let mut cache_creation = 0i64;
    let mut unknown_cost = 0i64;
    let mut known_cost_usd = 0f64;
    let mut memory_by_kind: HashMap<String, RunMemoryKind> = HashMap::new();

    for row in &rows {
        let meta: Option<Value> = row
            .metadata
            .as_ref()
            .and_then(|j| serde_json::from_str(j.0.get()).ok());
        let obj = meta.as_ref().and_then(Value::as_object);

        match row.metric.as_str() {
            "llm.completion" => {
                calls += 1;
                input_tokens += safe_count(obj.and_then(|m| m.get("inputTokens")));
                output_tokens += safe_count(obj.and_then(|m| m.get("outputTokens")));
                total_tokens += i64::from(row.quantity);
                cached_input += safe_count(obj.and_then(|m| m.get("cachedInputTokens")));
                cache_creation += safe_count(obj.and_then(|m| m.get("cacheCreationInputTokens")));
                if let Some(cost) = obj
                    .and_then(|m| m.get("costUsd"))
                    .and_then(Value::as_f64)
                    .filter(|&c| c >= 0.0)
                {
                    known_cost_usd += cost;
                } else {
                    unknown_cost += 1;
                }
            }
            "memory.recall" | "memory.commit" => {
                let kind = obj
                    .and_then(|m| m.get("kind"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("unknown")
                    .to_owned();
                let entry = memory_by_kind.entry(kind.clone()).or_insert(RunMemoryKind {
                    kind,
                    recalls: 0,
                    commits: 0,
                    failures: 0,
                });
                if row.metric == "memory.recall" {
                    entry.recalls += 1;
                } else {
                    entry.commits += 1;
                }
                if obj.and_then(|m| m.get("ok")).and_then(Value::as_bool) == Some(false) {
                    entry.failures += 1;
                }
            }
            _ => {}
        }
    }

    let mut kinds: Vec<RunMemoryKind> = memory_by_kind.into_values().collect();
    let mut recalls = 0i64;
    let mut commits = 0i64;
    let mut failures = 0i64;
    for k in &kinds {
        recalls += k.recalls;
        commits += k.commits;
        failures += k.failures;
    }
    kinds.sort_by(|a, b| {
        let av = a.recalls + a.commits;
        let bv = b.recalls + b.commits;
        bv.cmp(&av).then_with(|| a.kind.cmp(&b.kind))
    });

    OpResult::ok(&RunUsageView {
        loaded_rows: rows.len(),
        truncated,
        row_cap: RUN_USAGE_ROW_CAP,
        llm: LlmUsageSummary {
            cache_creation_input_tokens: cache_creation,
            cached_input_tokens: cached_input,
            calls,
            input_tokens,
            known_cost_usd,
            output_tokens,
            total_tokens,
            unknown_cost_calls: unknown_cost,
        },
        memory: MemoryUsageSummary {
            commits,
            failures,
            kinds,
            recalls,
        },
    })
}

fn safe_count(val: Option<&Value>) -> i64 {
    val.and_then(Value::as_f64)
        .filter(|&n| n >= 0.0)
        .map(|n| n as i64)
        .unwrap_or(0)
}
