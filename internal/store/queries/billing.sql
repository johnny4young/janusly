-- Billing reads/writes: SQL usage aggregations, the per-workflow
-- budget override, and the workflow-scope month spend for the composite
-- budget gate (workflow override -> org default -> none).

-- Exact per-metric totals and event counts across the billing window.
-- name: SumUsageEventsForBilling :many
SELECT
  metric,
  coalesce(sum(quantity), 0)::bigint AS total_quantity,
  count(*)::bigint AS event_count
FROM usage_events
WHERE org_id = $1 AND created_at >= sqlc.arg(since)::timestamptz
GROUP BY metric
ORDER BY metric;

-- Deterministic dimensional breakdown over the full billing window, bounded by
-- group count (callers pass cap + 1 to detect group truncation).
-- name: AggregateUsageBreakdownForBilling :many
WITH parsed AS (
  SELECT
    quantity,
    created_at,
    metadata,
    CASE
      WHEN jsonb_typeof(metadata->'costUsd') = 'number'
        AND abs((metadata->>'costUsd')::numeric) <= 1e300
      THEN (metadata->>'costUsd')::numeric
    END AS cost_num,
    CASE
      WHEN jsonb_typeof(metadata->'latencyMs') = 'number'
        AND abs((metadata->>'latencyMs')::numeric) <= 1e300
      THEN (metadata->>'latencyMs')::numeric
    END AS latency_num
  FROM usage_events
  WHERE org_id = $1 AND created_at >= sqlc.arg(since)::timestamptz
),
grouped AS (
  SELECT
    (CASE WHEN sqlc.arg(by_provider)::boolean THEN
      CASE WHEN jsonb_typeof(metadata->'provider') = 'string' AND metadata->>'provider' <> ''
        THEN metadata->>'provider' ELSE 'unknown' END
    ELSE '' END)::text AS provider,
    (CASE WHEN sqlc.arg(by_model)::boolean THEN
      CASE WHEN jsonb_typeof(metadata->'model') = 'string' AND metadata->>'model' <> ''
        THEN metadata->>'model' ELSE 'unknown' END
    ELSE '' END)::text AS model,
    (CASE WHEN sqlc.arg(by_mode)::boolean THEN
      CASE WHEN jsonb_typeof(metadata->'mode') = 'string' AND metadata->>'mode' <> ''
        THEN metadata->>'mode' ELSE 'unknown' END
    ELSE '' END)::text AS mode,
    (CASE WHEN sqlc.arg(by_day)::boolean THEN
      CASE WHEN created_at IS NOT NULL
        THEN to_char(created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD') ELSE 'unknown' END
    ELSE '' END)::text AS day,
    (CASE WHEN sqlc.arg(by_node)::boolean THEN
      CASE WHEN jsonb_typeof(metadata->'nodeId') = 'string' AND metadata->>'nodeId' <> ''
        THEN metadata->>'nodeId' ELSE 'unknown' END
    ELSE '' END)::text AS node,
    (CASE WHEN sqlc.arg(by_workflow)::boolean THEN
      CASE WHEN jsonb_typeof(metadata->'workflowId') = 'string' AND metadata->>'workflowId' <> ''
        THEN metadata->>'workflowId' ELSE 'unknown' END
    ELSE '' END)::text AS workflow,
    coalesce(sum(quantity), 0)::bigint AS quantity,
    count(*)::bigint AS call_count,
    count(*) FILTER (WHERE jsonb_typeof(metadata->'mode') = 'string' AND metadata->>'mode' = 'fallback')::bigint AS fallback_count,
    count(cost_num)::bigint AS cost_count,
    sum(cost_num) AS cost_sum,
    count(latency_num)::bigint AS latency_count,
    percentile_disc(ARRAY[0.50, 0.95]) WITHIN GROUP (ORDER BY latency_num) FILTER (WHERE latency_num IS NOT NULL) AS latency_pcts,
    avg(latency_num) AS latency_avg
  FROM parsed
  GROUP BY 1, 2, 3, 4, 5, 6
)
SELECT
  provider, model, mode, day, node, workflow,
  quantity, call_count, fallback_count,
  sum(call_count) OVER ()::bigint AS total_event_count,
  cost_count,
  CASE
    WHEN cost_sum IS NULL OR abs(cost_sum) < 1e-307 OR abs(cost_sum) > 1e308 THEN 0::double precision
    ELSE cost_sum::double precision
  END AS cost_usd,
  latency_count,
  CASE
    WHEN latency_pcts[1] IS NULL OR abs(latency_pcts[1]) < 1e-307 OR abs(latency_pcts[1]) > 1e308 THEN 0::double precision
    ELSE latency_pcts[1]::double precision
  END AS latency_p50_ms,
  CASE
    WHEN latency_pcts[2] IS NULL OR abs(latency_pcts[2]) < 1e-307 OR abs(latency_pcts[2]) > 1e308 THEN 0::double precision
    ELSE latency_pcts[2]::double precision
  END AS latency_p95_ms,
  CASE
    WHEN latency_avg IS NULL OR abs(latency_avg) < 1e-307 OR abs(latency_avg) > 1e308 THEN 0::double precision
    ELSE latency_avg::double precision
  END AS latency_avg_ms
FROM grouped
ORDER BY
  (cost_count > 0) DESC,
  cost_usd DESC,
  quantity DESC,
  call_count DESC,
  provider COLLATE "C" ASC,
  model COLLATE "C" ASC,
  mode COLLATE "C" ASC,
  day COLLATE "C" ASC,
  node COLLATE "C" ASC,
  workflow COLLATE "C" ASC
LIMIT sqlc.arg(group_limit)::int;

-- Exact totals of a window per model, split by whether the call ran inside a run.
-- Simulated calls count as calls but add no cost and no tokens.
-- name: ListUsageCostModels :many
SELECT
  (CASE WHEN jsonb_typeof(metadata->'provider') = 'string' THEN metadata->>'provider' ELSE 'unknown' END)::text AS provider,
  (CASE WHEN jsonb_typeof(metadata->'model') = 'string' THEN metadata->>'model' ELSE 'unknown' END)::text AS model,
  (run_id IS NULL OR run_id = '')::boolean AS without_run,
  count(*)::bigint AS calls,
  count(*) FILTER (WHERE metadata->'providerSimulated' = 'true'::jsonb)::bigint AS simulated_calls,
  count(*) FILTER (WHERE jsonb_typeof(metadata->'costUsd') = 'number'
    AND metadata->'providerSimulated' IS DISTINCT FROM 'true'::jsonb)::bigint AS priced_calls,
  coalesce(sum(greatest((metadata->>'costUsd')::double precision, 0))
    FILTER (WHERE jsonb_typeof(metadata->'costUsd') = 'number'
      AND metadata->'providerSimulated' IS DISTINCT FROM 'true'::jsonb), 0)::double precision AS cost_usd,
  sum(CASE WHEN jsonb_typeof(metadata->'inputTokens') = 'number' AND metadata->'providerSimulated' IS DISTINCT FROM 'true'::jsonb
    THEN greatest((metadata->>'inputTokens')::double precision, 0) ELSE 0 END)::double precision AS input_tokens,
  sum(CASE WHEN jsonb_typeof(metadata->'cachedInputTokens') = 'number' AND metadata->'providerSimulated' IS DISTINCT FROM 'true'::jsonb
    THEN greatest((metadata->>'cachedInputTokens')::double precision, 0) ELSE 0 END)::double precision AS cached_input_tokens,
  sum(CASE WHEN jsonb_typeof(metadata->'cacheCreationInputTokens') = 'number' AND metadata->'providerSimulated' IS DISTINCT FROM 'true'::jsonb
    THEN greatest((metadata->>'cacheCreationInputTokens')::double precision, 0) ELSE 0 END)::double precision AS cache_creation_input_tokens,
  sum(CASE WHEN jsonb_typeof(metadata->'outputTokens') = 'number' AND metadata->'providerSimulated' IS DISTINCT FROM 'true'::jsonb
    THEN greatest((metadata->>'outputTokens')::double precision, 0) ELSE 0 END)::double precision AS output_tokens
FROM usage_events
WHERE org_id = $1 AND metric = 'llm.completion'
  AND created_at >= sqlc.arg(since)::timestamptz
GROUP BY 1, 2, 3
ORDER BY 1, 2, 3;

-- The newest bounded slice of in-run calls, grouped per run, node and model.
-- Only counters and identifiers leave the slice: never prompts or aiError.
-- name: ListUsageCostSteps :many
WITH slice AS (
  SELECT run_id, metadata, created_at FROM usage_events
  WHERE org_id = $1 AND metric = 'llm.completion'
    AND created_at >= sqlc.arg(since)::timestamptz
    AND run_id <> ''
    AND (sqlc.narg(model)::text IS NULL OR (CASE WHEN jsonb_typeof(metadata->'model') = 'string' THEN metadata->>'model' ELSE 'unknown' END)::text = sqlc.narg(model)::text)
  ORDER BY created_at DESC NULLS LAST
  LIMIT sqlc.arg(row_cap)
)
SELECT
  run_id::text AS run_id,
  (CASE WHEN jsonb_typeof(metadata->'nodeId') = 'string' THEN metadata->>'nodeId' ELSE '' END)::text AS node_id,
  (CASE WHEN jsonb_typeof(metadata->'provider') = 'string' THEN metadata->>'provider' ELSE 'unknown' END)::text AS provider,
  (CASE WHEN jsonb_typeof(metadata->'model') = 'string' THEN metadata->>'model' ELSE 'unknown' END)::text AS model,
  min(created_at)::timestamptz AS oldest_at,
  count(*)::bigint AS calls,
  count(*) FILTER (WHERE metadata->'providerSimulated' = 'true'::jsonb)::bigint AS simulated_calls,
  count(*) FILTER (WHERE jsonb_typeof(metadata->'costUsd') = 'number'
    AND metadata->'providerSimulated' IS DISTINCT FROM 'true'::jsonb)::bigint AS priced_calls,
  coalesce(sum(greatest((metadata->>'costUsd')::double precision, 0))
    FILTER (WHERE jsonb_typeof(metadata->'costUsd') = 'number'
      AND metadata->'providerSimulated' IS DISTINCT FROM 'true'::jsonb), 0)::double precision AS cost_usd,
  sum(CASE WHEN jsonb_typeof(metadata->'inputTokens') = 'number' AND metadata->'providerSimulated' IS DISTINCT FROM 'true'::jsonb
    THEN greatest((metadata->>'inputTokens')::double precision, 0) ELSE 0 END)::double precision AS input_tokens,
  sum(CASE WHEN jsonb_typeof(metadata->'cachedInputTokens') = 'number' AND metadata->'providerSimulated' IS DISTINCT FROM 'true'::jsonb
    THEN greatest((metadata->>'cachedInputTokens')::double precision, 0) ELSE 0 END)::double precision AS cached_input_tokens,
  sum(CASE WHEN jsonb_typeof(metadata->'cacheCreationInputTokens') = 'number' AND metadata->'providerSimulated' IS DISTINCT FROM 'true'::jsonb
    THEN greatest((metadata->>'cacheCreationInputTokens')::double precision, 0) ELSE 0 END)::double precision AS cache_creation_input_tokens,
  sum(CASE WHEN jsonb_typeof(metadata->'outputTokens') = 'number' AND metadata->'providerSimulated' IS DISTINCT FROM 'true'::jsonb
    THEN greatest((metadata->>'outputTokens')::double precision, 0) ELSE 0 END)::double precision AS output_tokens
FROM slice
GROUP BY 1, 2, 3, 4
ORDER BY 1, 2, 3, 4;

-- name: ListUsageCostRuns :many
SELECT r.id, coalesce(w.name, r.input_json->'workflow'->>'name', '')::text AS workflow_name
FROM runs r
LEFT JOIN workflows w ON w.id = r.workflow_id AND w.org_id = r.org_id
WHERE r.org_id = $1 AND r.id = ANY(sqlc.arg(run_ids)::text[]);

-- name: GetWorkflowBudget :one
SELECT id, org_id, workflow_id, monthly_usd, warn_percent, policy,
       updated_by, created_at, updated_at
FROM workflow_budgets
WHERE org_id = $1 AND workflow_id = $2;

-- name: UpsertWorkflowBudget :one
INSERT INTO workflow_budgets (id, org_id, workflow_id, monthly_usd, warn_percent, policy, updated_by)
VALUES ($1, $2, $3, $4, $5, $6, $7)
ON CONFLICT (org_id, workflow_id) DO UPDATE
SET monthly_usd = EXCLUDED.monthly_usd,
    warn_percent = EXCLUDED.warn_percent,
    policy = EXCLUDED.policy,
    updated_by = EXCLUDED.updated_by,
    updated_at = now()
RETURNING id, org_id, workflow_id, monthly_usd, warn_percent, policy,
          updated_by, created_at, updated_at;

-- name: SumWorkflowSpendThisMonth :one
SELECT sum((metadata->>'costUsd')::double precision)::double precision
FROM usage_events
WHERE org_id = $1 AND metric = 'llm.completion'
  AND metadata->>'workflowId' = sqlc.arg(workflow_id)::text
  AND created_at >= date_trunc('month', now())
  AND jsonb_typeof(metadata->'costUsd') = 'number';

-- The dispatcher resolves the run's saved-workflow id for the composite
-- budget gate; ad-hoc runs fall back to their run-scoped identity.
-- name: GetRunWorkflowID :one
SELECT coalesce(wv.workflow_id, r.workflow_version_id)
FROM runs r
LEFT JOIN workflow_versions wv ON wv.id = r.workflow_version_id
WHERE r.id = $1;
