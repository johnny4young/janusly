use chrono::{DateTime, Utc};
use sqlx::{PgPool, Postgres, Transaction};

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct BillingMetricSummaryRow {
    pub metric: String,
    pub total_quantity: i64,
    pub event_count: i64,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct BillingBreakdownRow {
    pub provider: String,
    pub model: String,
    pub mode: String,
    pub day: String,
    pub node: String,
    pub workflow: String,
    pub quantity: i64,
    pub call_count: i64,
    pub fallback_count: i64,
    pub total_event_count: i64,
    pub cost_count: i64,
    pub cost_usd: f64,
    pub latency_count: i64,
    pub latency_p50_ms: f64,
    pub latency_p95_ms: f64,
    pub latency_avg_ms: f64,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct BillingBreakdownQuery {
    pub by_provider: bool,
    pub by_model: bool,
    pub by_mode: bool,
    pub by_day: bool,
    pub by_node: bool,
    pub by_workflow: bool,
    pub group_limit: i32,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct WorkflowBudgetRow {
    pub id: String,
    pub org_id: String,
    pub workflow_id: String,
    pub monthly_usd: f64,
    pub warn_percent: i32,
    pub policy: String,
    pub updated_by: Option<String>,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
}

const SUM_USAGE_SQL: &str = "\
SELECT metric, \
       coalesce(sum(quantity), 0)::bigint AS total_quantity, \
       count(*)::bigint AS event_count \
FROM usage_events \
WHERE org_id = $1 AND created_at >= $2 \
GROUP BY metric \
ORDER BY metric";

const AGGREGATE_BREAKDOWN_SQL: &str = "\
WITH parsed AS ( \
  SELECT quantity, created_at, metadata, \
    CASE WHEN jsonb_typeof(metadata->'costUsd') = 'number' AND abs((metadata->>'costUsd')::numeric) <= 1e300 \
      THEN (metadata->>'costUsd')::numeric END AS cost_num, \
    CASE WHEN jsonb_typeof(metadata->'latencyMs') = 'number' AND abs((metadata->>'latencyMs')::numeric) <= 1e300 \
      THEN (metadata->>'latencyMs')::numeric END AS latency_num \
  FROM usage_events \
  WHERE org_id = $1 AND created_at >= $2 \
), grouped AS ( \
  SELECT \
    (CASE WHEN $3 THEN CASE WHEN jsonb_typeof(metadata->'provider') = 'string' AND metadata->>'provider' <> '' THEN metadata->>'provider' ELSE 'unknown' END ELSE '' END)::text AS provider, \
    (CASE WHEN $4 THEN CASE WHEN jsonb_typeof(metadata->'model') = 'string' AND metadata->>'model' <> '' THEN metadata->>'model' ELSE 'unknown' END ELSE '' END)::text AS model, \
    (CASE WHEN $5 THEN CASE WHEN jsonb_typeof(metadata->'mode') = 'string' AND metadata->>'mode' <> '' THEN metadata->>'mode' ELSE 'unknown' END ELSE '' END)::text AS mode, \
    (CASE WHEN $6 THEN CASE WHEN created_at IS NOT NULL THEN to_char(created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD') ELSE 'unknown' END ELSE '' END)::text AS day, \
    (CASE WHEN $7 THEN CASE WHEN jsonb_typeof(metadata->'nodeId') = 'string' AND metadata->>'nodeId' <> '' THEN metadata->>'nodeId' ELSE 'unknown' END ELSE '' END)::text AS node, \
    (CASE WHEN $8 THEN CASE WHEN jsonb_typeof(metadata->'workflowId') = 'string' AND metadata->>'workflowId' <> '' THEN metadata->>'workflowId' ELSE 'unknown' END ELSE '' END)::text AS workflow, \
    coalesce(sum(quantity), 0)::bigint AS quantity, \
    count(*)::bigint AS call_count, \
    count(*) FILTER (WHERE jsonb_typeof(metadata->'mode') = 'string' AND metadata->>'mode' = 'fallback')::bigint AS fallback_count, \
    count(cost_num)::bigint AS cost_count, \
    sum(cost_num) AS cost_sum, \
    count(latency_num)::bigint AS latency_count, \
    percentile_disc(ARRAY[0.50, 0.95]) WITHIN GROUP (ORDER BY latency_num) FILTER (WHERE latency_num IS NOT NULL) AS latency_pcts, \
    avg(latency_num) AS latency_avg \
  FROM parsed \
  GROUP BY 1, 2, 3, 4, 5, 6 \
) \
SELECT provider, model, mode, day, node, workflow, \
  quantity, call_count, fallback_count, \
  sum(call_count) OVER ()::bigint AS total_event_count, \
  cost_count, \
  CASE WHEN cost_sum IS NULL OR abs(cost_sum) < 1e-307 OR abs(cost_sum) > 1e308 THEN 0::double precision ELSE cost_sum::double precision END AS cost_usd, \
  latency_count, \
  CASE WHEN latency_pcts[1] IS NULL OR abs(latency_pcts[1]) < 1e-307 OR abs(latency_pcts[1]) > 1e308 THEN 0::double precision ELSE latency_pcts[1]::double precision END AS latency_p50_ms, \
  CASE WHEN latency_pcts[2] IS NULL OR abs(latency_pcts[2]) < 1e-307 OR abs(latency_pcts[2]) > 1e308 THEN 0::double precision ELSE latency_pcts[2]::double precision END AS latency_p95_ms, \
  CASE WHEN latency_avg IS NULL OR abs(latency_avg) < 1e-307 OR abs(latency_avg) > 1e308 THEN 0::double precision ELSE latency_avg::double precision END AS latency_avg_ms \
FROM grouped \
ORDER BY \
  (cost_count > 0) DESC, cost_usd DESC, quantity DESC, call_count DESC, \
  provider COLLATE \"C\" ASC, model COLLATE \"C\" ASC, mode COLLATE \"C\" ASC, \
  day COLLATE \"C\" ASC, node COLLATE \"C\" ASC, workflow COLLATE \"C\" ASC \
LIMIT $9";

pub async fn sum_usage_events_for_billing(
    pool: &PgPool,
    org_id: &str,
    since: DateTime<Utc>,
) -> Result<Vec<BillingMetricSummaryRow>, sqlx::Error> {
    sqlx::query_as::<_, BillingMetricSummaryRow>(SUM_USAGE_SQL)
        .bind(org_id)
        .bind(since)
        .fetch_all(pool)
        .await
}

pub async fn sum_usage_events_for_billing_tx(
    tx: &mut Transaction<'_, Postgres>,
    org_id: &str,
    since: DateTime<Utc>,
) -> Result<Vec<BillingMetricSummaryRow>, sqlx::Error> {
    sqlx::query_as::<_, BillingMetricSummaryRow>(SUM_USAGE_SQL)
        .bind(org_id)
        .bind(since)
        .fetch_all(&mut **tx)
        .await
}

pub async fn aggregate_usage_breakdown_for_billing(
    pool: &PgPool,
    org_id: &str,
    since: DateTime<Utc>,
    q: BillingBreakdownQuery,
) -> Result<Vec<BillingBreakdownRow>, sqlx::Error> {
    sqlx::query_as::<_, BillingBreakdownRow>(AGGREGATE_BREAKDOWN_SQL)
        .bind(org_id)
        .bind(since)
        .bind(q.by_provider)
        .bind(q.by_model)
        .bind(q.by_mode)
        .bind(q.by_day)
        .bind(q.by_node)
        .bind(q.by_workflow)
        .bind(q.group_limit)
        .fetch_all(pool)
        .await
}

pub async fn aggregate_usage_breakdown_for_billing_tx(
    tx: &mut Transaction<'_, Postgres>,
    org_id: &str,
    since: DateTime<Utc>,
    q: BillingBreakdownQuery,
) -> Result<Vec<BillingBreakdownRow>, sqlx::Error> {
    sqlx::query_as::<_, BillingBreakdownRow>(AGGREGATE_BREAKDOWN_SQL)
        .bind(org_id)
        .bind(since)
        .bind(q.by_provider)
        .bind(q.by_model)
        .bind(q.by_mode)
        .bind(q.by_day)
        .bind(q.by_node)
        .bind(q.by_workflow)
        .bind(q.group_limit)
        .fetch_all(&mut **tx)
        .await
}

pub async fn sum_org_spend_this_month(
    pool: &PgPool,
    org_id: &str,
) -> Result<Option<f64>, sqlx::Error> {
    sqlx::query_scalar::<_, Option<f64>>(
        "SELECT sum((metadata->>'costUsd')::double precision) \
         FROM usage_events \
         WHERE org_id = $1 AND metric = 'llm.completion' \
           AND created_at >= date_trunc('month', now()) \
           AND jsonb_typeof(metadata->'costUsd') = 'number'",
    )
    .bind(org_id)
    .fetch_one(pool)
    .await
}

pub async fn sum_workflow_spend_this_month(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
) -> Result<Option<f64>, sqlx::Error> {
    sqlx::query_scalar::<_, Option<f64>>(
        "SELECT sum((metadata->>'costUsd')::double precision)::double precision \
         FROM usage_events \
         WHERE org_id = $1 AND metric = 'llm.completion' \
           AND metadata->>'workflowId' = $2 \
           AND created_at >= date_trunc('month', now()) \
           AND jsonb_typeof(metadata->'costUsd') = 'number'",
    )
    .bind(org_id)
    .bind(workflow_id)
    .fetch_one(pool)
    .await
}

pub async fn get_workflow_budget(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
) -> Result<Option<WorkflowBudgetRow>, sqlx::Error> {
    sqlx::query_as::<_, WorkflowBudgetRow>(
        "SELECT id, org_id, workflow_id, monthly_usd, warn_percent, policy, \
                updated_by, created_at, updated_at \
         FROM workflow_budgets \
         WHERE org_id = $1 AND workflow_id = $2",
    )
    .bind(org_id)
    .bind(workflow_id)
    .fetch_optional(pool)
    .await
}

pub struct UpsertWorkflowBudgetParams<'a> {
    pub id: &'a str,
    pub org_id: &'a str,
    pub workflow_id: &'a str,
    pub monthly_usd: f64,
    pub warn_percent: i32,
    pub policy: &'a str,
    pub updated_by: Option<&'a str>,
}

pub async fn upsert_workflow_budget(
    pool: &PgPool,
    params: UpsertWorkflowBudgetParams<'_>,
) -> Result<WorkflowBudgetRow, sqlx::Error> {
    sqlx::query_as::<_, WorkflowBudgetRow>(
        "INSERT INTO workflow_budgets (id, org_id, workflow_id, monthly_usd, warn_percent, policy, updated_by) \
         VALUES ($1, $2, $3, $4, $5, $6, $7) \
         ON CONFLICT (org_id, workflow_id) DO UPDATE \
         SET monthly_usd = EXCLUDED.monthly_usd, \
             warn_percent = EXCLUDED.warn_percent, \
             policy = EXCLUDED.policy, \
             updated_by = EXCLUDED.updated_by, \
             updated_at = now() \
         RETURNING id, org_id, workflow_id, monthly_usd, warn_percent, policy, \
                   updated_by, created_at, updated_at",
    )
    .bind(params.id)
    .bind(params.org_id)
    .bind(params.workflow_id)
    .bind(params.monthly_usd)
    .bind(params.warn_percent)
    .bind(params.policy)
    .bind(params.updated_by)
    .fetch_one(pool)
    .await
}

pub async fn workflow_exists(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (SELECT 1 FROM workflows WHERE id = $1 AND org_id = $2)",
    )
    .bind(workflow_id)
    .bind(org_id)
    .fetch_one(pool)
    .await
}
