use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::Duration;

use axum::body::{to_bytes, Body};
use axum::extract::{Extension, Path, State};
use axum::http::header::{self, HeaderValue};
use axum::http::{HeaderMap, Method, Response, StatusCode, Uri};
use chrono::{Duration as ChronoDuration, Utc};
use janusly_core::orgconfig::{get_definition, json_number, resolve_one};
use janusly_core::rbac::Role;
use janusly_core::wire::format_millis_utc;
use janusly_db::billing::{
    self as db_bill, BillingBreakdownQuery, BillingBreakdownRow, UpsertWorkflowBudgetParams,
};
use janusly_db::credentials::{insert_audit_log_row, NewAuditLog};
use janusly_db::org_admin as db_org;
use regex::Regex;
use serde::Deserialize;
use serde_json::{Map, Value};
use sqlx::PgPool;
use uuid::Uuid;

use crate::auth::{AuthContext, RouteGate};
use crate::response::{write_unversioned, OpResult};
use crate::routes::{authenticate_and_gate, query_first, query_pairs};
use crate::{AppState, RequestId};

const USAGE_WINDOW_DAYS: i64 = 30;
const USAGE_BREAKDOWN_GROUP_CAP: usize = 1000;
const USAGE_EXPORT_GROUP_CAP: usize = 50_000;
const BILLING_QUERY_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_BODY_BYTES: usize = 1 << 20;

static CSV_FORMULA_SHAPE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s*[=+\-@]").unwrap());

const AUTH_ONLY_GATE: RouteGate = RouteGate {
    role: None,
    permission: None,
};

const BUDGET_WRITE_GATE: RouteGate = RouteGate {
    role: Some(Role::Admin),
    permission: Some("org.config.write"),
};

pub async fn get_billing_usage(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, AUTH_ONLY_GATE).await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    write_unversioned(billing_usage_core(&state, &ctx, &uri).await)
}

pub async fn export_billing_usage(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, AUTH_ONLY_GATE).await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    billing_usage_export_core(&state, &ctx, &uri).await
}

pub async fn get_billing_budget(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, AUTH_ONLY_GATE).await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    write_unversioned(billing_budget_core(&state, &ctx, &uri).await)
}

pub async fn set_workflow_budget(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(workflow_id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, BUDGET_WRITE_GATE)
            .await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    write_unversioned(workflow_budget_core(&state, &ctx, &workflow_id, body).await)
}

fn parse_breakdown_dimensions(raw: &str) -> Result<Vec<&'static str>, String> {
    let mut dims = Vec::new();
    for token in raw.split(',') {
        let t = token.trim();
        if t.is_empty() {
            continue;
        }
        let known = match t {
            "provider" => "provider",
            "model" => "model",
            "mode" => "mode",
            "day" => "day",
            "node" => "node",
            "workflow" => "workflow",
            other => return Err(other.to_owned()),
        };
        if !dims.contains(&known) {
            dims.push(known);
        }
    }
    Ok(dims)
}

fn breakdown_query(dims: &[&str], group_cap: usize) -> BillingBreakdownQuery {
    let mut q = BillingBreakdownQuery {
        group_limit: (group_cap + 1) as i32,
        ..Default::default()
    };
    for &d in dims {
        match d {
            "provider" => q.by_provider = true,
            "model" => q.by_model = true,
            "mode" => q.by_mode = true,
            "day" => q.by_day = true,
            "node" => q.by_node = true,
            "workflow" => q.by_workflow = true,
            _ => {}
        }
    }
    q
}

fn breakdown_dim_value<'a>(row: &'a BillingBreakdownRow, dim: &str) -> &'a str {
    match dim {
        "provider" => &row.provider,
        "model" => &row.model,
        "mode" => &row.mode,
        "day" => &row.day,
        "node" => &row.node,
        "workflow" => &row.workflow,
        _ => "unknown",
    }
}

fn format_breakdown_rows(
    mut rows: Vec<BillingBreakdownRow>,
    dims: &[&str],
    group_cap: usize,
) -> (Vec<Value>, i64, bool) {
    let total_events = rows.first().map_or(0, |r| r.total_event_count);
    let truncated = rows.len() > group_cap;
    if truncated {
        rows.truncate(group_cap);
    }
    let out: Vec<Value> = rows
        .iter()
        .map(|row| {
            let key = dims
                .iter()
                .map(|&d| format!("{d}={}", breakdown_dim_value(row, d)))
                .collect::<Vec<_>>()
                .join("|");
            let cost_usd = if row.cost_count > 0 {
                json_number(row.cost_usd)
            } else {
                Value::Null
            };
            let latency = if row.latency_count > 0 {
                serde_json::json!({
                    "avgMs": json_number(row.latency_avg_ms),
                    "p50Ms": json_number(row.latency_p50_ms),
                    "p95Ms": json_number(row.latency_p95_ms),
                })
            } else {
                serde_json::json!({
                    "avgMs": Value::Null,
                    "p50Ms": Value::Null,
                    "p95Ms": Value::Null,
                })
            };
            let mut bucket = Map::new();
            bucket.insert("callCount".to_owned(), Value::from(row.call_count));
            bucket.insert("costUsd".to_owned(), cost_usd);
            bucket.insert("fallbackCount".to_owned(), Value::from(row.fallback_count));
            bucket.insert("key".to_owned(), Value::String(key));
            bucket.insert("latency".to_owned(), latency);
            bucket.insert("quantity".to_owned(), Value::from(row.quantity));
            for &dim in dims {
                bucket.insert(
                    dim.to_owned(),
                    Value::String(breakdown_dim_value(row, dim).to_owned()),
                );
            }
            Value::Object(bucket)
        })
        .collect();
    (out, total_events, truncated)
}

async fn billing_usage_core(state: &AppState, ctx: &AuthContext, uri: &Uri) -> OpResult {
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return OpResult::internal_error();
    };
    let pairs = query_pairs(uri);
    let raw = query_first(&pairs, "breakdown").unwrap_or("");
    let dims = match parse_breakdown_dimensions(raw) {
        Ok(d) => d,
        Err(unknown) => {
            let mut params = Map::new();
            params.insert("dimension".to_owned(), Value::String(unknown));
            return OpResult::error(
                StatusCode::BAD_REQUEST,
                "billing_unknown_breakdown_dimension",
                "Unknown breakdown dimension: {{dimension}}",
                Some(params),
            );
        }
    };

    let since = Utc::now() - ChronoDuration::days(USAGE_WINDOW_DAYS);
    if dims.is_empty() {
        let Ok(Ok(rows)) = tokio::time::timeout(
            BILLING_QUERY_TIMEOUT,
            db_bill::sum_usage_events_for_billing(pool, &ctx.org_id, since),
        )
        .await
        else {
            return OpResult::internal_error();
        };
        let mut summary = Map::with_capacity(rows.len());
        for row in rows {
            summary.insert(row.metric, Value::from(row.total_quantity));
        }
        return OpResult::ok(&Value::Object(summary));
    }

    let query_fut = async {
        let mut tx = pool.begin().await?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .execute(&mut *tx)
            .await?;
        let sum_rows = db_bill::sum_usage_events_for_billing_tx(&mut tx, &ctx.org_id, since).await?;
        let mut summary = Map::with_capacity(sum_rows.len());
        let mut event_count = 0i64;
        for row in sum_rows {
            event_count += row.event_count;
            summary.insert(row.metric, Value::from(row.total_quantity));
        }
        let breakdown_rows = db_bill::aggregate_usage_breakdown_for_billing_tx(
            &mut tx,
            &ctx.org_id,
            since,
            breakdown_query(&dims, USAGE_BREAKDOWN_GROUP_CAP),
        )
        .await?;
        let (breakdown, _, truncated) =
            format_breakdown_rows(breakdown_rows, &dims, USAGE_BREAKDOWN_GROUP_CAP);
        Ok::<_, sqlx::Error>((summary, breakdown, event_count, truncated))
    };

    let Ok(Ok((summary, breakdown, event_count, truncated))) =
        tokio::time::timeout(BILLING_QUERY_TIMEOUT, query_fut).await
    else {
        return OpResult::internal_error();
    };

    OpResult::ok(&serde_json::json!({
        "breakdown": breakdown,
        "eventCount": event_count,
        "summary": Value::Object(summary),
        "truncated": truncated,
        "windowDays": USAGE_WINDOW_DAYS,
    }))
}

fn csv_cell_str(s: &str) -> String {
    let mut val = if CSV_FORMULA_SHAPE.is_match(s) {
        format!("'{s}")
    } else {
        s.to_owned()
    };
    if val.contains(['"', ',', '\r', '\n']) {
        val = format!("\"{}\"", val.replace('"', "\"\""));
    }
    val
}

fn csv_cell_value(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => csv_cell_str(s),
        Value::Number(n) => csv_cell_str(&n.to_string()),
        Value::Bool(b) => csv_cell_str(if *b { "true" } else { "false" }),
        other => csv_cell_str(&other.to_string()),
    }
}

async fn billing_usage_export_core(
    state: &AppState,
    ctx: &AuthContext,
    uri: &Uri,
) -> Response<Body> {
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };
    let pairs = query_pairs(uri);
    let raw = query_first(&pairs, "breakdown").unwrap_or("");
    let mut dims = match parse_breakdown_dimensions(raw) {
        Ok(d) => d,
        Err(unknown) => {
            let mut params = Map::new();
            params.insert("dimension".to_owned(), Value::String(unknown));
            return write_unversioned(OpResult::error(
                StatusCode::BAD_REQUEST,
                "billing_unknown_breakdown_dimension",
                "Unknown breakdown dimension: {{dimension}}",
                Some(params),
            ));
        }
    };
    if dims.is_empty() {
        dims = vec!["workflow", "model", "day"];
    }

    let since = Utc::now() - ChronoDuration::days(USAGE_WINDOW_DAYS);
    let Ok(Ok(rows)) = tokio::time::timeout(
        BILLING_QUERY_TIMEOUT,
        db_bill::aggregate_usage_breakdown_for_billing(
            pool,
            &ctx.org_id,
            since,
            breakdown_query(&dims, USAGE_EXPORT_GROUP_CAP),
        ),
    )
    .await
    else {
        return write_unversioned(OpResult::internal_error());
    };

    let (breakdown, event_count, truncated) =
        format_breakdown_rows(rows, &dims, USAGE_EXPORT_GROUP_CAP);

    let mut header_cols: Vec<&str> = dims.clone();
    header_cols.extend_from_slice(&[
        "quantity",
        "callCount",
        "fallbackCount",
        "costUsd",
        "latencyP50Ms",
        "latencyP95Ms",
        "latencyAvgMs",
    ]);

    let mut lines = Vec::with_capacity(breakdown.len() + 1);
    lines.push(
        header_cols
            .iter()
            .map(|c| csv_cell_str(c))
            .collect::<Vec<_>>()
            .join(","),
    );
    for bucket in &breakdown {
        let mut cells = Vec::with_capacity(header_cols.len());
        for &dim in &dims {
            cells.push(csv_cell_value(bucket.get(dim).unwrap_or(&Value::Null)));
        }
        let latency = bucket.get("latency");
        for field in ["quantity", "callCount", "fallbackCount", "costUsd"] {
            cells.push(csv_cell_value(bucket.get(field).unwrap_or(&Value::Null)));
        }
        for lfield in ["p50Ms", "p95Ms", "avgMs"] {
            let v = latency
                .and_then(|l| l.get(lfield))
                .unwrap_or(&Value::Null);
            cells.push(csv_cell_value(v));
        }
        lines.push(cells.join(","));
    }

    let audit_id = Uuid::new_v4().to_string();
    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let meta = serde_json::json!({
        "dimensions": dims.join(","),
        "eventCount": event_count,
        "rowCount": breakdown.len(),
        "truncated": truncated,
        "windowDays": USAGE_WINDOW_DAYS,
    });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor_id,
            action: "billing.usage.exported",
            target_type: None,
            target_id: None,
            metadata: &meta,
        },
    )
    .await;

    let filename = format!("janusly-usage-{}.csv", Utc::now().format("%Y-%m-%d"));
    let body = format!("{}\r\n", lines.join("\r\n"));
    let mut res = Response::builder()
        .status(StatusCode::OK)
        .body(Body::from(body))
        .unwrap();
    let h = res.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/csv; charset=utf-8"),
    );
    if let Ok(disp) = HeaderValue::from_str(&format!("attachment; filename=\"{filename}\"")) {
        h.insert(header::CONTENT_DISPOSITION, disp);
    }
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        header::HeaderName::from_static("x-janusly-truncated"),
        HeaderValue::from_static(if truncated { "true" } else { "false" }),
    );
    res
}

#[derive(Debug, Clone)]
struct BudgetCheckResult {
    allowed: bool,
    monthly_usd_spent: f64,
    monthly_usd_limit: Option<f64>,
    policy: String,
    warning_percent: f64,
    warning_threshold_crossed: bool,
    exceeded_at: Option<&'static str>,
    resolved_scope: Option<&'static str>,
}

async fn load_org_config_value(pool: &PgPool, org_id: &str, key: &str) -> Value {
    let Some(def) = get_definition(key) else {
        return Value::Null;
    };
    let mut tenant_rows = HashMap::new();
    if let Ok(Some(raw)) = db_org::get_org_config_value(pool, org_id, key).await
        && let Ok(v) = serde_json::from_str::<Value>(raw.0.get())
    {
        tenant_rows.insert(key.to_owned(), v);
    }
    let lookup_env = |name: &str| std::env::var(name).ok();
    resolve_one(def, &tenant_rows, &lookup_env).0
}

async fn check_org_budget(pool: &PgPool, org_id: &str) -> BudgetCheckResult {
    let limit = load_org_config_value(pool, org_id, "ai.budgetMonthlyUsd")
        .await
        .as_f64()
        .unwrap_or(0.0);
    let policy_raw = load_org_config_value(pool, org_id, "ai.budgetExceededPolicy")
        .await
        .as_str()
        .unwrap_or("")
        .to_owned();
    let policy = if policy_raw.is_empty() {
        "warn".to_owned()
    } else {
        policy_raw
    };
    let mut warn_percent = load_org_config_value(pool, org_id, "ai.budgetWarnPercent")
        .await
        .as_f64()
        .unwrap_or(0.0);
    if warn_percent <= 0.0 {
        warn_percent = 80.0;
    }
    if limit <= 0.0 {
        return BudgetCheckResult {
            allowed: true,
            monthly_usd_spent: 0.0,
            monthly_usd_limit: None,
            policy,
            warning_percent: warn_percent,
            warning_threshold_crossed: false,
            exceeded_at: None,
            resolved_scope: None,
        };
    }

    let spent = db_bill::sum_org_spend_this_month(pool, org_id)
        .await
        .ok()
        .flatten()
        .unwrap_or(0.0);
    let exceeded = spent >= limit;
    BudgetCheckResult {
        allowed: policy != "block" || !exceeded,
        monthly_usd_spent: spent,
        monthly_usd_limit: Some(limit),
        policy,
        warning_percent: warn_percent,
        warning_threshold_crossed: spent >= limit * warn_percent / 100.0,
        exceeded_at: exceeded.then_some("org"),
        resolved_scope: Some("org"),
    }
}

fn combine_scoped(org: BudgetCheckResult, wf: BudgetCheckResult) -> BudgetCheckResult {
    if !wf.allowed {
        return wf;
    }
    if !org.allowed {
        return org;
    }
    if wf.exceeded_at.is_some() {
        return wf;
    }
    if org.exceeded_at.is_some() {
        return org;
    }
    if wf.warning_threshold_crossed {
        return wf;
    }
    if org.warning_threshold_crossed {
        return org;
    }
    wf
}

async fn check_scoped_budget(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
) -> BudgetCheckResult {
    let org_res = check_org_budget(pool, org_id).await;
    if workflow_id.is_empty() {
        return org_res;
    }
    let Ok(Some(row)) = db_bill::get_workflow_budget(pool, org_id, workflow_id).await else {
        return org_res;
    };
    if row.monthly_usd <= 0.0 {
        return org_res;
    }
    let limit = row.monthly_usd;
    let policy = if row.policy == "block" {
        "block".to_owned()
    } else {
        "warn".to_owned()
    };
    let mut warn_percent = f64::from(row.warn_percent);
    if warn_percent <= 0.0 {
        warn_percent = 80.0;
    }
    let spent = db_bill::sum_workflow_spend_this_month(pool, org_id, workflow_id)
        .await
        .ok()
        .flatten()
        .unwrap_or(0.0);
    let exceeded = spent >= limit;
    let wf_res = BudgetCheckResult {
        allowed: policy != "block" || !exceeded,
        monthly_usd_spent: spent,
        monthly_usd_limit: Some(limit),
        policy,
        warning_percent: warn_percent,
        warning_threshold_crossed: spent >= limit * warn_percent / 100.0,
        exceeded_at: exceeded.then_some("workflow"),
        resolved_scope: Some("workflow"),
    };
    combine_scoped(org_res, wf_res)
}

async fn billing_budget_core(state: &AppState, ctx: &AuthContext, uri: &Uri) -> OpResult {
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return OpResult::internal_error();
    };
    let pairs = query_pairs(uri);
    let workflow_id = query_first(&pairs, "workflowId").unwrap_or("");
    let res = check_scoped_budget(pool, &ctx.org_id, workflow_id).await;
    let limit_val = res
        .monthly_usd_limit
        .map(json_number)
        .unwrap_or(Value::Null);
    OpResult::ok(&serde_json::json!({
        "allowed": res.allowed,
        "exceededAt": res.exceeded_at,
        "monthlyUsdLimit": limit_val,
        "monthlyUsdSpent": json_number(res.monthly_usd_spent),
        "policy": res.policy,
        "resolvedScope": res.resolved_scope,
        "warningPercent": json_number(res.warning_percent),
        "warningThresholdCrossed": res.warning_threshold_crossed,
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WorkflowBudgetBody {
    monthly_usd: Option<f64>,
    #[serde(default)]
    warn_percent: Option<f64>,
    #[serde(default)]
    policy: Option<String>,
}

async fn workflow_budget_core(
    state: &AppState,
    ctx: &AuthContext,
    workflow_id: &str,
    body: Body,
) -> OpResult {
    if workflow_id.is_empty() {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "billing_workflow_id_required",
            "workflowId path segment is required",
            None,
        );
    }
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return OpResult::internal_error();
    };
    match db_bill::workflow_exists(pool, &ctx.org_id, workflow_id).await {
        Ok(true) => {}
        Ok(false) => {
            return OpResult::error(
                StatusCode::NOT_FOUND,
                "workflow_not_found",
                "Workflow not found",
                None,
            );
        }
        Err(_) => return OpResult::internal_error(),
    }

    let Ok(bytes) = to_bytes(body, MAX_BODY_BYTES).await else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "billing_monthly_usd_invalid",
            "monthlyUsd must be a finite number >= 0",
            None,
        );
    };
    let parsed = match serde_json::from_slice::<WorkflowBudgetBody>(&bytes) {
        Ok(b) => b,
        Err(_) => {
            return OpResult::error(
                StatusCode::BAD_REQUEST,
                "billing_monthly_usd_invalid",
                "monthlyUsd must be a finite number >= 0",
                None,
            );
        }
    };
    let Some(monthly_usd) = parsed.monthly_usd else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "billing_monthly_usd_invalid",
            "monthlyUsd must be a finite number >= 0",
            None,
        );
    };
    if !monthly_usd.is_finite() || monthly_usd < 0.0 {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "billing_monthly_usd_invalid",
            "monthlyUsd must be a finite number >= 0",
            None,
        );
    }

    let mut warn_percent = 80i32;
    if let Some(wp) = parsed.warn_percent {
        if !wp.is_finite() || wp.fract() != 0.0 || !(0.0..=100.0).contains(&wp) {
            return OpResult::error(
                StatusCode::BAD_REQUEST,
                "billing_warn_percent_invalid",
                "warnPercent must be an integer between 0 and 100",
                None,
            );
        }
        warn_percent = wp as i32;
    }

    let policy = match parsed.policy.as_deref() {
        None => "warn",
        Some("warn") => "warn",
        Some("block") => "block",
        Some(_) => {
            return OpResult::error(
                StatusCode::BAD_REQUEST,
                "billing_policy_invalid",
                "policy must be 'warn' or 'block'",
                None,
            );
        }
    };

    let before = db_bill::get_workflow_budget(pool, &ctx.org_id, workflow_id)
        .await
        .ok()
        .flatten()
        .map(|existing| {
            serde_json::json!({
                "monthlyUsd": json_number(existing.monthly_usd),
                "policy": existing.policy,
                "warnPercent": existing.warn_percent,
            })
        });

    let budget_id = format!("wb-{workflow_id}-{}", ctx.org_id);
    let updated_by = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let row = match db_bill::upsert_workflow_budget(
        pool,
        UpsertWorkflowBudgetParams {
            id: &budget_id,
            org_id: &ctx.org_id,
            workflow_id,
            monthly_usd,
            warn_percent,
            policy,
            updated_by,
        },
    )
    .await
    {
        Ok(r) => r,
        Err(_) => return OpResult::internal_error(),
    };

    let after = serde_json::json!({
        "monthlyUsd": json_number(row.monthly_usd),
        "policy": row.policy,
        "warnPercent": row.warn_percent,
    });
    let audit_id = Uuid::new_v4().to_string();
    let audit_meta = serde_json::json!({
        "after": after,
        "before": before,
        "scope": "workflow",
        "workflowId": workflow_id,
    });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: updated_by,
            action: "billing.budget.configured",
            target_type: Some("workflow"),
            target_id: Some(workflow_id),
            metadata: &audit_meta,
        },
    )
    .await;

    let created_at = row
        .created_at
        .map(|t| Value::String(format_millis_utc(t)))
        .unwrap_or(Value::Null);
    let updated_at = row
        .updated_at
        .map(|t| Value::String(format_millis_utc(t)))
        .unwrap_or(Value::Null);
    OpResult::ok(&serde_json::json!({
        "createdAt": created_at,
        "id": row.id,
        "monthlyUsd": json_number(row.monthly_usd),
        "orgId": row.org_id,
        "policy": row.policy,
        "updatedAt": updated_at,
        "updatedBy": row.updated_by,
        "warnPercent": row.warn_percent,
        "workflowId": row.workflow_id,
    }))
}
