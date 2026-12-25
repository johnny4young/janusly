-- Org config, audit, snippets, onboarding, alerts, reports, misc.

-- The payload carries how many nodes just became claimable, so the
-- listener wakes that many workers instead of one (fan-out) or all of
-- them (every start waking eight claim transactions). Identical payloads
-- inside one transaction are deduplicated by PostgreSQL, which is why the
-- count rides the payload rather than repeated notifications.
-- name: NotifyWake :exec
SELECT pg_notify('janusly_wake', sqlc.arg(run_id)::text || ':' || sqlc.arg(ready)::int::text);

-- name: ListOrgHTTPConfig :many
SELECT key, value_json FROM org_configs
WHERE org_id = $1 AND category = 'http';

-- Deferred hard cascade for tombstoned workflows: one data-modifying CTE
-- purges the expired workflows plus their versions, metadata, status pages,
-- budgets, input presets, recovery qualifications, schedule entries and
-- improvement suggestions atomically — either the whole family goes or none
-- of it does. The schema has no foreign keys, so this list is the cascade.
-- name: PurgeExpiredSoftDeletedWorkflows :one
WITH expired_workflows AS (
  SELECT id, org_id FROM workflows
  WHERE deleted_at IS NOT NULL AND deleted_at <= sqlc.arg(cutoff)::timestamptz
),
deleted_versions AS (
  DELETE FROM workflow_versions
  WHERE (org_id, workflow_id) IN (SELECT org_id, id FROM expired_workflows)
  RETURNING 1
),
deleted_metadata AS (
  DELETE FROM workflow_metadata
  WHERE (org_id, workflow_id) IN (SELECT org_id, id FROM expired_workflows)
  RETURNING 1
),
deleted_status_pages AS (
  DELETE FROM workflow_status_pages
  WHERE (org_id, workflow_id) IN (SELECT org_id, id FROM expired_workflows)
  RETURNING 1
),
deleted_budgets AS (
  DELETE FROM workflow_budgets
  WHERE (org_id, workflow_id) IN (SELECT org_id, id FROM expired_workflows)
  RETURNING 1
),
deleted_presets AS (
  DELETE FROM workflow_input_presets
  WHERE (org_id, workflow_id) IN (SELECT org_id, id FROM expired_workflows)
  RETURNING 1
),
deleted_qualifications AS (
  DELETE FROM workflow_recovery_qualifications
  WHERE (org_id, workflow_id) IN (SELECT org_id, id FROM expired_workflows)
  RETURNING 1
),
deleted_schedules AS (
  DELETE FROM schedule_entries
  WHERE (org_id, workflow_id) IN (SELECT org_id, id FROM expired_workflows)
  RETURNING 1
),
deleted_improvements AS (
  DELETE FROM workflow_improvements
  WHERE (org_id, workflow_id) IN (SELECT org_id, id FROM expired_workflows)
  RETURNING 1
),
deleted_workflows AS (
  DELETE FROM workflows
  WHERE id IN (SELECT id FROM expired_workflows)
  RETURNING id
)
SELECT count(*)::int AS rows_deleted FROM deleted_workflows;

-- name: GetOrgConfigValue :one
SELECT value_json FROM org_configs WHERE org_id = $1 AND key = $2;

-- Operator-facing audit-trail reader: org-scoped, optional action PREFIX,
-- actor and since filters, `(created_at, id)` DESC keyset so history pages
-- backward without repeats or skips on shared timestamps. The caller folds an
-- upper time bound into the keyset and over-fetches limit+1 for hasMore.
-- name: QueryAuditLogs :many
SELECT * FROM audit_logs
WHERE org_id = $1
  AND (sqlc.narg(action_prefix)::text IS NULL OR action LIKE replace(replace(replace(sqlc.narg(action_prefix), '\', '\\'), '%', '\%'), '_', '\_') || '%')
  AND (sqlc.narg(actor)::text IS NULL OR user_id = sqlc.narg(actor))
  AND (sqlc.narg(since)::timestamptz IS NULL OR created_at >= sqlc.narg(since))
  AND (created_at < @before_created_at
       OR (created_at = @before_created_at AND id < @before_id))
ORDER BY created_at DESC, id DESC
LIMIT @page_limit;

-- An agent's MCP tool calls in a window, served by the actor index: every
-- call, the writes it was allowed and the calls refused.
-- name: CountAuditToolCalls :one
SELECT count(*)::int AS calls,
  count(*) FILTER (WHERE metadata->>'write' = 'true' AND metadata->>'allowed' = 'true')::int AS writes,
  count(*) FILTER (WHERE metadata->>'allowed' = 'false')::int AS refused
FROM audit_logs
WHERE org_id = @org_id AND user_id = @actor::text AND action = 'mcp.tool.invoked'
  AND created_at >= @since AND created_at < @until;

-- Janusly AI's requests in a window. It only proposes, so it has no writes; a
-- proposal the server guarded is a refusal. Guard and backoff rows annotate a
-- generation already counted.
-- name: CountAuditAICalls :one
SELECT count(*) FILTER (WHERE action NOT IN ('ai.generation.candidates_backoff', 'ai.workflow.proposal_guarded'))::int AS calls,
  count(*) FILTER (WHERE action = 'ai.workflow.proposal_guarded')::int AS refused
FROM audit_logs
WHERE org_id = @org_id AND action LIKE @action_prefix::text || '%' AND created_at >= @since AND created_at < @until;

-- Rate limiter: one O(1) UPSERT per request — the fixed window lives in
-- the PK, so a fresh window is an insert and a repeat hit an increment.
-- name: BumpRateWindow :one
INSERT INTO rate_limit_windows (name, key, window_start, count, expires_at)
VALUES ($1, $2, $3, 1, $4)
ON CONFLICT (name, key, window_start)
DO UPDATE SET count = rate_limit_windows.count + 1
RETURNING count;

-- name: CleanupExpiredRateWindows :execrows
DELETE FROM rate_limit_windows WHERE expires_at < now();

-- Org-config rows for the layered catalog read. The closed catalog is
-- ~69 keys; the 200 cap guards a pathological row count, like the
-- contract's defensive limit.
-- name: ListOrgConfigRows :many
SELECT key, value_json, updated_at FROM org_configs WHERE org_id = $1 LIMIT 200;

-- name: UpsertOrgConfigValue :exec
INSERT INTO org_configs (id, org_id, key, value_json, category, description, value_type, updated_by, updated_at)
VALUES ($1, $2, $3, $4, $5, $6, $7, $8, now())
ON CONFLICT (org_id, key)
DO UPDATE SET value_json = EXCLUDED.value_json, updated_by = EXCLUDED.updated_by, updated_at = now();

-- name: PurgeExpiredSoftDeletedWorkflowsForOrg :one
WITH expired_workflows AS (
  SELECT w.id, w.org_id FROM workflows w
  WHERE w.org_id = sqlc.arg(target_org)::text AND w.deleted_at IS NOT NULL
    AND w.deleted_at <= sqlc.arg(cutoff)::timestamptz
),
deleted_versions AS (
  DELETE FROM workflow_versions
  WHERE (org_id, workflow_id) IN (SELECT org_id, id FROM expired_workflows)
  RETURNING 1
),
deleted_metadata AS (
  DELETE FROM workflow_metadata
  WHERE (org_id, workflow_id) IN (SELECT org_id, id FROM expired_workflows)
  RETURNING 1
),
deleted_status_pages AS (
  DELETE FROM workflow_status_pages
  WHERE (org_id, workflow_id) IN (SELECT org_id, id FROM expired_workflows)
  RETURNING 1
),
deleted_budgets AS (
  DELETE FROM workflow_budgets
  WHERE (org_id, workflow_id) IN (SELECT org_id, id FROM expired_workflows)
  RETURNING 1
),
deleted_presets AS (
  DELETE FROM workflow_input_presets
  WHERE (org_id, workflow_id) IN (SELECT org_id, id FROM expired_workflows)
  RETURNING 1
),
deleted_qualifications AS (
  DELETE FROM workflow_recovery_qualifications
  WHERE (org_id, workflow_id) IN (SELECT org_id, id FROM expired_workflows)
  RETURNING 1
),
deleted_schedules AS (
  DELETE FROM schedule_entries
  WHERE (org_id, workflow_id) IN (SELECT org_id, id FROM expired_workflows)
  RETURNING 1
),
deleted_improvements AS (
  DELETE FROM workflow_improvements
  WHERE (org_id, workflow_id) IN (SELECT org_id, id FROM expired_workflows)
  RETURNING 1
),
deleted_workflows AS (
  DELETE FROM workflows WHERE id IN (SELECT id FROM expired_workflows)
  RETURNING 1
)
SELECT count(*) FROM deleted_workflows;

-- name: DeleteExpiredAuditLogsBatch :execrows
DELETE FROM audit_logs WHERE id IN (
  SELECT a.id FROM audit_logs a
  WHERE a.org_id = sqlc.arg(target_org)::text
    AND a.created_at < sqlc.arg(cutoff)::timestamptz
    AND (a.hold_until IS NULL OR a.hold_until <= now())
  LIMIT sqlc.arg(batch_size));

-- Orgs holding data old enough to POSSIBLY be expired — bounded by each
-- table's catalog FLOOR (run_events/memory_entries >= 7 days or memory
-- retain_until <= now(), audit/usage/runs/dead_letters/recovery_feedback >= 30),
-- so an org with only fresh data never enters the sweep loop at all.
-- One existence probe per org instead of a scan over every aged row: each
-- recursive step walks to the next distinct org through the table's index.
-- Run events carry no org, so their probe walks the org's runs oldest-first
-- and stops at the first aged event.
-- name: ListOrgsWithRetainableData :many
WITH RECURSIVE run_orgs AS (
  SELECT min(org_id) AS org_id FROM runs
  UNION ALL
  SELECT (SELECT min(r.org_id) FROM runs r WHERE r.org_id > run_orgs.org_id)
  FROM run_orgs WHERE run_orgs.org_id IS NOT NULL
), audit_orgs AS (
  SELECT min(org_id) AS org_id FROM audit_logs
  UNION ALL
  SELECT (SELECT min(a.org_id) FROM audit_logs a WHERE a.org_id > audit_orgs.org_id)
  FROM audit_orgs WHERE audit_orgs.org_id IS NOT NULL
), usage_orgs AS (
  SELECT min(org_id) AS org_id FROM usage_events
  UNION ALL
  SELECT (SELECT min(u.org_id) FROM usage_events u WHERE u.org_id > usage_orgs.org_id)
  FROM usage_orgs WHERE usage_orgs.org_id IS NOT NULL
), trigger_orgs AS (
  SELECT min(org_id) AS org_id FROM trigger_events
  WHERE run_id IS NULL AND status NOT IN ('buffered', 'backfilling')
  UNION ALL
  SELECT (
    SELECT min(te.org_id) FROM trigger_events te
    WHERE te.run_id IS NULL AND te.status NOT IN ('buffered', 'backfilling')
      AND te.org_id > trigger_orgs.org_id
  )
  FROM trigger_orgs WHERE trigger_orgs.org_id IS NOT NULL
), dead_letter_orgs AS (
  SELECT min(org_id) AS org_id FROM dead_letters
  WHERE status IN ('replayed', 'resolved')
  UNION ALL
  SELECT (
    SELECT min(dl.org_id) FROM dead_letters dl
    WHERE dl.status IN ('replayed', 'resolved')
      AND dl.org_id > dead_letter_orgs.org_id
  )
  FROM dead_letter_orgs WHERE dead_letter_orgs.org_id IS NOT NULL
), recovery_feedback_orgs AS (
  SELECT min(org_id) AS org_id FROM recovery_feedback
  UNION ALL
  SELECT (SELECT min(rf.org_id) FROM recovery_feedback rf WHERE rf.org_id > recovery_feedback_orgs.org_id)
  FROM recovery_feedback_orgs WHERE recovery_feedback_orgs.org_id IS NOT NULL
), memory_orgs AS (
  SELECT min(org_id) AS org_id FROM memory_entries
  UNION ALL
  SELECT (SELECT min(m.org_id) FROM memory_entries m WHERE m.org_id > memory_orgs.org_id)
  FROM memory_orgs WHERE memory_orgs.org_id IS NOT NULL
)
SELECT org_id::text AS org_id FROM run_orgs
WHERE org_id IS NOT NULL
  AND (
    EXISTS (
      SELECT 1 FROM runs r
      JOIN run_events re ON re.run_id = r.id
      WHERE r.org_id = run_orgs.org_id AND re.created_at < now() - interval '7 days'
      ORDER BY r.created_at LIMIT 1)
    OR EXISTS (
      SELECT 1 FROM runs r
      WHERE r.org_id = run_orgs.org_id
        AND r.status IN ('succeeded', 'failed', 'cancelled', 'timed_out')
        AND r.created_at < now() - interval '30 days'
      LIMIT 1)
  )
UNION
SELECT org_id::text FROM trigger_orgs
WHERE org_id IS NOT NULL
  AND EXISTS (
    SELECT 1 FROM trigger_events te
    WHERE te.org_id = trigger_orgs.org_id
      AND te.run_id IS NULL
      AND te.status NOT IN ('buffered', 'backfilling')
      AND te.created_at < now() - interval '30 days'
  )
UNION
SELECT org_id::text FROM dead_letter_orgs
WHERE org_id IS NOT NULL
  AND EXISTS (
    SELECT 1 FROM dead_letters dl
    WHERE dl.org_id = dead_letter_orgs.org_id
      AND dl.status IN ('replayed', 'resolved')
      AND dl.created_at < now() - interval '30 days'
  )
UNION
SELECT org_id::text FROM audit_orgs
WHERE org_id IS NOT NULL
  AND EXISTS (SELECT 1 FROM audit_logs a WHERE a.org_id = audit_orgs.org_id AND a.created_at < now() - interval '30 days')
UNION
SELECT org_id::text FROM usage_orgs
WHERE org_id IS NOT NULL
  AND EXISTS (SELECT 1 FROM usage_events u WHERE u.org_id = usage_orgs.org_id AND u.created_at < now() - interval '30 days')
UNION
SELECT org_id::text FROM recovery_feedback_orgs
WHERE org_id IS NOT NULL
  AND EXISTS (
    SELECT 1 FROM recovery_feedback rf
    WHERE rf.org_id = recovery_feedback_orgs.org_id
      AND rf.created_at < now() - interval '30 days'
      AND (rf.hold_until IS NULL OR rf.hold_until <= now())
  )
UNION
SELECT org_id::text FROM memory_orgs
WHERE org_id IS NOT NULL
  AND (
    EXISTS (
      SELECT 1 FROM memory_entries m
      WHERE m.org_id = memory_orgs.org_id
        AND m.created_at < now() - interval '7 days'
        AND (m.hold_until IS NULL OR m.hold_until <= now())
    )
    OR EXISTS (
      SELECT 1 FROM memory_entries m
      WHERE m.org_id = memory_orgs.org_id
        AND m.retain_until <= now()
        AND (m.hold_until IS NULL OR m.hold_until <= now())
    )
  );

-- One read for every org's retention windows — the sweep resolves the
-- layer chain in memory instead of one config query per org/table.
-- name: ListRetentionConfigRows :many
SELECT org_id, key, value_json FROM org_configs WHERE key LIKE 'retention.%';

-- Operations LLM cost rollup: aggregate the COMPLETE rolling window in
-- Postgres, rank provider/model groups by operator value, and fold every
-- group past the first 100 into one explicit aggregated remainder — the
-- totals stay exact while the response cardinality stays bounded.
-- name: QueryCostByProvider :many
WITH grouped AS (
  SELECT
    CASE WHEN jsonb_typeof(metadata->'provider') = 'string'
      THEN metadata->>'provider' ELSE 'unknown' END AS provider,
    CASE WHEN jsonb_typeof(metadata->'model') = 'string'
      THEN metadata->>'model' ELSE 'unknown' END AS model,
    sum(CASE WHEN jsonb_typeof(metadata->'costUsd') = 'number'
      THEN greatest((metadata->>'costUsd')::double precision, 0) ELSE 0 END)::double precision AS usd,
    sum(greatest(quantity, 0))::double precision AS tokens,
    sum(CASE WHEN jsonb_typeof(metadata->'inputTokens') = 'number'
      THEN greatest((metadata->>'inputTokens')::double precision, 0) ELSE 0 END)::double precision AS input_tokens,
    sum(CASE WHEN jsonb_typeof(metadata->'cachedInputTokens') = 'number'
      THEN greatest((metadata->>'cachedInputTokens')::double precision, 0) ELSE 0 END)::double precision AS cached_input_tokens,
    sum(CASE WHEN jsonb_typeof(metadata->'cacheCreationInputTokens') = 'number'
      THEN greatest((metadata->>'cacheCreationInputTokens')::double precision, 0) ELSE 0 END)::double precision AS cache_creation_input_tokens,
    count(*)::double precision AS calls
  FROM usage_events
  WHERE org_id = sqlc.arg(target_org)::text
    AND metric = 'llm.completion'
    AND created_at >= sqlc.arg(since)::timestamptz
  GROUP BY 1, 2
), ranked AS (
  SELECT grouped.*, row_number() OVER (
    ORDER BY usd DESC, tokens DESC, provider, model) AS group_rank
  FROM grouped
), bucketed AS (
  SELECT
    CASE WHEN group_rank <= 100 THEN provider ELSE '__other__' END AS provider,
    CASE WHEN group_rank <= 100 THEN model ELSE '__other__' END AS model,
    group_rank > 100 AS aggregated,
    usd, tokens, input_tokens, cached_input_tokens, cache_creation_input_tokens, calls
  FROM ranked
)
SELECT
  provider, model,
  sum(usd)::double precision AS usd,
  sum(tokens)::double precision AS tokens,
  sum(input_tokens)::double precision AS input_tokens,
  sum(cached_input_tokens)::double precision AS cached_input_tokens,
  sum(cache_creation_input_tokens)::double precision AS cache_creation_input_tokens,
  sum(calls)::double precision AS calls,
  aggregated
FROM bucketed
GROUP BY aggregated, provider, model
ORDER BY aggregated, usd DESC, tokens DESC, provider, model;

-- Milliseconds, like audit.Writer: the trail cursor carries no finer time.
-- name: InsertAuditLogRow :exec
INSERT INTO audit_logs (id, org_id, user_id, action, target_type, target_id, metadata, created_at)
VALUES ($1, $2, $3, $4, $5, $6, $7, date_trunc('milliseconds', now()));

-- name: TripWorkflowCircuitBreaker :execrows
UPDATE workflows SET status = 'paused_circuit_breaker', paused_reason = sqlc.arg(reason)
WHERE org_id = $1 AND id = $2 AND status = 'active' AND deleted_at IS NULL;

-- name: ListCalibratableApproaches :many
SELECT DISTINCT approach_label FROM recovery_feedback
WHERE org_id = $1 AND raw_confidence IS NOT NULL
  AND created_at >= now() - make_interval(days => sqlc.arg(window_days)::int);

-- name: ListAlertPolicies :many
SELECT * FROM alert_policies WHERE org_id = $1 ORDER BY created_at DESC, id DESC LIMIT 200;

-- name: ListEnabledAlertPolicies :many
SELECT * FROM alert_policies WHERE org_id = $1 AND trigger = $2 AND enabled ORDER BY created_at ASC LIMIT 100;

-- name: GetAlertPolicy :one
SELECT * FROM alert_policies WHERE org_id = $1 AND id = $2;

-- name: InsertAlertPolicy :exec
INSERT INTO alert_policies (id, org_id, name, trigger, parameters, channels, cooldown_seconds, enabled, created_by)
VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9);

-- name: UpdateAlertPolicy :execrows
UPDATE alert_policies
SET name = COALESCE(sqlc.narg(new_name), name),
    parameters = COALESCE(sqlc.narg(new_parameters), parameters),
    channels = COALESCE(sqlc.narg(new_channels), channels),
    cooldown_seconds = COALESCE(sqlc.narg(new_cooldown_seconds), cooldown_seconds),
    enabled = COALESCE(sqlc.narg(new_enabled), enabled),
    updated_at = now()
WHERE org_id = $1 AND id = $2;

-- name: DeleteAlertPolicy :execrows
DELETE FROM alert_policies WHERE org_id = $1 AND id = $2;

-- Claim-before-deliver. The cooldown check and the record insert must be
-- ONE atomic decision: two replicas evaluating the same trigger otherwise
-- both observe an empty window and both page. The advisory lock
-- serializes the (org, policy, dedupe key) triple for the claim
-- transaction; the row lands with the fail-safe outcome and is settled
-- after delivery, so a crash mid-delivery reads as undelivered.
-- name: AcquireAlertDedupeLock :exec
SELECT pg_advisory_xact_lock(hashtextextended($1::text, 0));

-- The key is held for the whole cooldown, or for one minute when a channel
-- was refused and none may have received the alert.
-- name: ClaimAlertDispatch :execrows
INSERT INTO alert_dispatches (id, org_id, policy_id, dedupe_key, outcome, channel_results, trigger_payload)
SELECT sqlc.arg(id), sqlc.arg(org_id), sqlc.arg(policy_id), sqlc.arg(dedupe_key),
       'failed', '[]'::jsonb, sqlc.arg(trigger_payload)
WHERE NOT EXISTS (
  SELECT 1 FROM alert_dispatches recent
  WHERE recent.org_id = sqlc.arg(org_id) AND recent.policy_id = sqlc.arg(policy_id)
    AND recent.dedupe_key = sqlc.arg(dedupe_key)
    AND recent.dispatched_at >= sqlc.arg(since)
    AND (recent.outcome = 'delivered' OR recent.dispatched_at >= now() - interval '1 minute'
      OR NOT jsonb_path_exists(recent.channel_results,
        '$[*].error ? (@ like_regex "^delivery_(http_|unreachable$)")')
      OR jsonb_path_exists(recent.channel_results,
        '$[*].error ? (@ like_regex "^delivery_(failed|timeout|http_504)$")')));

-- name: SettleAlertDispatch :exec
UPDATE alert_dispatches SET outcome = $2, channel_results = $3 WHERE id = $1;

-- name: ListRecentAlertDispatches :many
SELECT d.*, p.name AS policy_name, p.trigger FROM alert_dispatches d
LEFT JOIN alert_policies p ON p.org_id = d.org_id AND p.id = d.policy_id
WHERE d.org_id = $1 AND (sqlc.narg(cursor)::timestamptz IS NULL OR d.dispatched_at < sqlc.narg(cursor))
ORDER BY d.dispatched_at DESC, d.id DESC
LIMIT sqlc.arg(page_limit);

-- name: ListAuditRowsForTargets :many
-- Both ends of a long trail: the origin explains the incident and the newest
-- rows hold its acknowledgement and closure.
WITH earliest AS (
  SELECT e.id FROM audit_logs e
  WHERE e.org_id = sqlc.arg(org_id) AND e.target_id = ANY(sqlc.arg(target_ids)::text[])
  ORDER BY e.created_at ASC, e.id ASC LIMIT sqlc.arg(earliest_rows)
), latest AS (
  SELECT l.id FROM audit_logs l
  WHERE l.org_id = sqlc.arg(org_id) AND l.target_id = ANY(sqlc.arg(target_ids)::text[])
  ORDER BY l.created_at DESC, l.id DESC LIMIT sqlc.arg(latest_rows)
)
SELECT a.id, a.action, a.target_type, a.target_id, a.user_id, a.metadata, a.created_at FROM audit_logs a
WHERE a.org_id = sqlc.arg(org_id) AND a.id IN (SELECT id FROM earliest UNION SELECT id FROM latest)
ORDER BY a.created_at ASC, a.id ASC;

-- name: CountAuditRowsForTargets :one
SELECT count(*)::int AS total FROM audit_logs
WHERE org_id = $1 AND target_id = ANY(sqlc.arg(target_ids)::text[]);

-- name: QueryTimeToFirstAction :one
WITH samples AS (
  SELECT extract(epoch FROM (item.first_action_at - item.created_at))::float8 AS seconds
  FROM recovery_items item
  JOIN dead_letters item_dlq ON item_dlq.org_id = item.org_id AND item_dlq.id = item.dead_letter_id
  JOIN runs item_run ON item_run.org_id = item.org_id AND item_run.id = item_dlq.run_id
  WHERE item.org_id = $1 AND item.created_at >= $2
    AND item.first_action_at IS NOT NULL AND item_run.replay_mode IS NULL
  UNION ALL
  SELECT extract(epoch FROM (coalesce(dlq.replay_claimed_at, dlq.replayed_at) - dlq.created_at))::float8 AS seconds
  FROM dead_letters dlq
  JOIN runs fallback_run ON fallback_run.org_id = dlq.org_id AND fallback_run.id = dlq.run_id
  WHERE dlq.org_id = $1 AND dlq.created_at >= $2
    AND coalesce(dlq.replay_claimed_at, dlq.replayed_at) IS NOT NULL
    AND fallback_run.replay_mode IS NULL
    AND NOT EXISTS (
      SELECT 1 FROM recovery_items item WHERE item.org_id = $1 AND item.dead_letter_id = dlq.id
    )
    AND NOT EXISTS (
      SELECT 1 FROM recovery_item_children child WHERE child.org_id = $1 AND child.dead_letter_id = dlq.id
    )
)
SELECT count(*) FILTER (WHERE seconds >= 0)::int AS sample_size,
       coalesce(avg(seconds) FILTER (WHERE seconds >= 0), -1)::float8 AS avg_seconds,
       coalesce(percentile_disc(0.95) WITHIN GROUP (ORDER BY seconds)
         FILTER (WHERE seconds >= 0), -1)::float8 AS p95_seconds
FROM samples;

-- name: UpsertExternalWorkflowPlaceholder :exec
INSERT INTO external_workflows (id, org_id, connection_id, external_workflow_id,
                                name, evidence_json, last_sequence)
VALUES ($1, $2, $3, $4, $4, '[]'::jsonb, -1)
ON CONFLICT (connection_id, external_workflow_id) DO NOTHING;

-- name: UpsertExternalWorkflowObservation :execrows
INSERT INTO external_workflows (id, org_id, connection_id, external_workflow_id,
                                name, version, snapshot_json, evidence_json,
                                last_sequence, last_event_id, last_observed_at)
VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
ON CONFLICT (connection_id, external_workflow_id) DO UPDATE SET
  name = excluded.name, version = excluded.version,
  snapshot_json = excluded.snapshot_json, evidence_json = excluded.evidence_json,
  last_sequence = excluded.last_sequence, last_event_id = excluded.last_event_id,
  last_observed_at = excluded.last_observed_at, updated_at = now()
WHERE external_workflows.last_sequence < excluded.last_sequence;

-- name: UpsertExternalStepObservation :execrows
INSERT INTO external_run_steps (id, org_id, connection_id, external_workflow_id,
                                external_run_id, external_step_id, name, status,
                                attempt, started_at, completed_at, snapshot_json,
                                evidence_json, last_sequence, last_event_id,
                                last_observed_at)
VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16)
ON CONFLICT (connection_id, external_run_id, external_step_id) DO UPDATE SET
  external_workflow_id = excluded.external_workflow_id, name = excluded.name,
  status = excluded.status, attempt = excluded.attempt,
  started_at = excluded.started_at, completed_at = excluded.completed_at,
  snapshot_json = excluded.snapshot_json, evidence_json = excluded.evidence_json,
  last_sequence = excluded.last_sequence, last_event_id = excluded.last_event_id,
  last_observed_at = excluded.last_observed_at, updated_at = now()
WHERE external_run_steps.last_sequence < excluded.last_sequence;

-- name: ClearParentNotification :exec
UPDATE runs SET parent_notification_after = NULL
WHERE id = $1 AND status = $2;

-- name: ListSnippets :many
SELECT * FROM snippets WHERE org_id = $1 ORDER BY lower(name) LIMIT 200;

-- name: GetSnippet :one
SELECT * FROM snippets WHERE org_id = $1 AND id = $2;

-- name: FindSnippetByName :one
SELECT * FROM snippets WHERE org_id = $1 AND lower(name) = lower($2);

-- name: InsertSnippet :one
INSERT INTO snippets (id, org_id, name, description, category, tags, builtin,
                      nodes_json, edges_json, entry_node_id, created_by)
VALUES ($1, $2, $3, $4, $5, $6, false, $7, $8, $9, $10)
RETURNING *;

-- name: UpdateSnippet :one
UPDATE snippets
SET name = $3, description = $4, category = $5, tags = $6,
    nodes_json = $7, edges_json = $8, entry_node_id = $9, updated_at = now()
WHERE org_id = $1 AND id = $2 AND builtin = false
RETURNING *;

-- name: DeleteSnippet :one
DELETE FROM snippets WHERE org_id = $1 AND id = $2 AND builtin = false
RETURNING *;

-- name: GetOnboardingProgress :one
SELECT * FROM onboarding_progress WHERE org_id = $1 AND user_id = $2;

-- name: EnsureOnboardingRow :exec
INSERT INTO onboarding_progress (id, org_id, user_id, step, status)
VALUES ($1, $2, $3, 'org_created', 'active')
ON CONFLICT (org_id, user_id) DO NOTHING;

-- name: SetOnboardingStep :exec
UPDATE onboarding_progress SET step = $3, updated_at = now()
WHERE org_id = $1 AND user_id = $2;

-- name: SetOnboardingStatus :execrows
UPDATE onboarding_progress
SET status = sqlc.arg(status),
    skipped_at = CASE WHEN sqlc.arg(status)::text = 'skipped' THEN now() ELSE NULL END,
    updated_at = now()
WHERE org_id = $1 AND user_id = $2 AND status != 'completed'
  AND status != sqlc.arg(status)::text;

-- name: CompleteOnboardingCas :execrows
UPDATE onboarding_progress
SET status = 'completed', step = 'completed', completed_at = now(), updated_at = now()
WHERE org_id = $1 AND user_id = $2 AND status != 'completed';

-- name: RestartOnboarding :execrows
UPDATE onboarding_progress
SET status = 'active', step = 'org_created', skipped_at = NULL,
    completed_at = NULL, restarted_at = now(), updated_at = now()
WHERE org_id = $1 AND user_id = $2;

-- name: ResolveOnboardingSignals :one
SELECT
  EXISTS(SELECT 1 FROM credentials c WHERE c.org_id = sqlc.arg(org_id)
         AND (sqlc.narg(since)::timestamptz IS NULL OR c.created_at >= sqlc.narg(since)::timestamptz)) AS credential_configured,
  EXISTS(SELECT 1 FROM audit_logs a WHERE a.org_id = sqlc.arg(org_id) AND a.action = 'workflow.pack_imported'
         AND (sqlc.narg(since)::timestamptz IS NULL OR a.created_at >= sqlc.narg(since)::timestamptz)) AS pack_installed,
  EXISTS(SELECT 1 FROM runs r WHERE r.org_id = sqlc.arg(org_id) AND r.status = 'succeeded'
         AND (sqlc.narg(since)::timestamptz IS NULL OR r.created_at >= sqlc.narg(since)::timestamptz)) AS first_run_succeeded,
  EXISTS(SELECT 1 FROM dead_letters d WHERE d.org_id = sqlc.arg(org_id)
         AND (sqlc.narg(since)::timestamptz IS NULL OR d.created_at >= sqlc.narg(since)::timestamptz)) AS failure_injected,
  (EXISTS(SELECT 1 FROM dead_letters d2 WHERE d2.org_id = sqlc.arg(org_id) AND d2.status IN ('replayed','resolved')
          AND (sqlc.narg(since)::timestamptz IS NULL OR d2.created_at >= sqlc.narg(since)::timestamptz))
   OR EXISTS(SELECT 1 FROM recovery_items ri WHERE ri.org_id = sqlc.arg(org_id) AND ri.status = 'resolved'
          AND (sqlc.narg(since)::timestamptz IS NULL OR ri.created_at >= sqlc.narg(since)::timestamptz))) AS recovery_applied;

-- The `memory.enabled=false` flip time backing the purge projection.
-- name: GetOrgConfigRevokedAt :one
SELECT updated_at FROM org_configs
WHERE org_id = $1 AND key = 'memory.enabled' AND value_json = 'false'::jsonb;

-- Worker-fleet heartbeats: one row per live process, beaten on an
-- interval. Staleness is derived at read time; rows silent for a day are
-- garbage from long-dead instances and ride the retention cadence out.
-- name: UpsertWorkerHeartbeat :exec
INSERT INTO worker_instances (instance_id, worker_concurrency, build_commit)
VALUES ($1, $2, $3)
ON CONFLICT (instance_id) DO UPDATE SET
  last_seen_at = now(),
  worker_concurrency = excluded.worker_concurrency,
  build_commit = excluded.build_commit;

-- name: ListWorkerInstances :many
SELECT instance_id, started_at, last_seen_at, worker_concurrency, build_commit
FROM worker_instances
ORDER BY started_at;

-- name: DeleteSilentWorkerInstances :execrows
DELETE FROM worker_instances WHERE last_seen_at < now() - interval '24 hours';

-- Weekly digest: tenant opt-in plus a leased, resumable per-recipient batch.
-- name: ListWeeklyDigestOptIns :many
SELECT org_id FROM org_configs
WHERE key = 'digest.weeklyEnabled' AND value_json = 'true'::jsonb
ORDER BY org_id;

-- name: ClaimWeeklyDigest :one
INSERT INTO org_digest_state
  (org_id, batch_started_at, delivered_recipients, lease_token, lease_expires_at, attempts)
VALUES (sqlc.arg(org_id), now(), '{}'::text[], sqlc.arg(lease_token)::text, now() + interval '5 minutes', 1)
ON CONFLICT (org_id) DO UPDATE SET
  batch_started_at = CASE WHEN org_digest_state.batch_started_at IS NULL THEN now()
                          ELSE org_digest_state.batch_started_at END,
  delivered_recipients = CASE WHEN org_digest_state.batch_started_at IS NULL THEN '{}'::text[]
                              ELSE org_digest_state.delivered_recipients END,
  lease_token = excluded.lease_token,
  lease_expires_at = excluded.lease_expires_at,
  attempts = CASE WHEN org_digest_state.batch_started_at IS NULL THEN 1
                  ELSE org_digest_state.attempts + 1 END,
  next_attempt_at = now(),
  last_error = NULL,
  updated_at = now()
WHERE (
    org_digest_state.batch_started_at IS NULL
    AND (org_digest_state.last_sent_at IS NULL
         OR org_digest_state.last_sent_at <= now() - interval '167 hours')
  ) OR (
    org_digest_state.batch_started_at IS NOT NULL
    AND org_digest_state.next_attempt_at <= now()
    AND (org_digest_state.lease_expires_at IS NULL OR org_digest_state.lease_expires_at <= now())
  )
RETURNING coalesce(lease_token, '')::text AS lease_token;

-- name: GetClaimedWeeklyDigestRecipients :one
SELECT delivered_recipients FROM org_digest_state
WHERE org_id = sqlc.arg(org_id) AND lease_token = sqlc.arg(lease_token)::text;

-- name: RecordWeeklyDigestRecipient :execrows
UPDATE org_digest_state
SET delivered_recipients = array_append(delivered_recipients, sqlc.arg(recipient)::text), updated_at = now()
WHERE org_id = sqlc.arg(org_id) AND lease_token = sqlc.arg(lease_token)::text
  AND NOT (sqlc.arg(recipient)::text = ANY(delivered_recipients));

-- name: RenewWeeklyDigestLease :execrows
UPDATE org_digest_state
SET lease_expires_at = now() + interval '5 minutes', updated_at = now()
WHERE org_id = sqlc.arg(org_id) AND lease_token = sqlc.arg(lease_token)::text;

-- name: RetryWeeklyDigest :execrows
UPDATE org_digest_state
SET lease_token = NULL, lease_expires_at = NULL,
    next_attempt_at = now() + interval '1 hour', last_error = sqlc.arg(last_error)::text, updated_at = now()
WHERE org_id = sqlc.arg(org_id) AND lease_token = sqlc.arg(lease_token)::text;

-- name: CompleteWeeklyDigest :execrows
UPDATE org_digest_state
SET last_sent_at = now(), batch_started_at = NULL,
    delivered_recipients = '{}'::text[], lease_token = NULL, lease_expires_at = NULL,
    attempts = 0, next_attempt_at = now(), last_error = NULL, updated_at = now()
WHERE org_id = sqlc.arg(org_id) AND lease_token = sqlc.arg(lease_token)::text;

-- name: ListOrgAdminEmails :many
SELECT DISTINCT email::text AS email FROM org_members
LEFT JOIN org_roles ON org_roles.org_id = org_members.org_id
  AND org_roles.name = org_members.role
WHERE org_members.org_id = $1
  AND (org_members.role = 'admin' OR org_roles.inherits_from = 'admin')
  AND email IS NOT NULL AND email <> ''
ORDER BY 1;

-- name: GetWeeklyDigestStats :one
SELECT
  (SELECT count(*) FROM runs r
    WHERE r.org_id = $1 AND r.replay_mode IS NULL
      AND r.created_at >= now() - interval '7 days'
      AND r.status = 'succeeded')::int AS succeeded,
  (SELECT count(*) FROM runs r
    WHERE r.org_id = $1 AND r.replay_mode IS NULL
      AND r.created_at >= now() - interval '7 days'
      AND r.status = 'failed')::int AS failed,
  (SELECT count(*) FROM dead_letters dl
    WHERE dl.org_id = $1 AND dl.status = 'open'
      AND dl.replay_mode IS NULL)::int AS open_dead_letters;
