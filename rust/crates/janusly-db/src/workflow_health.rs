use chrono::{DateTime, Utc};
use serde_json::value::RawValue;
use sqlx::types::Json;
use sqlx::{FromRow, PgPool};

#[derive(Debug, Clone, FromRow)]
pub struct WorkflowHealthSnapshotRow {
    pub id: String,
    pub version: i32,
    pub dag_json: Json<Box<RawValue>>,
    pub slo_json: Option<Json<Box<RawValue>>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct WorkflowHealthSignalsRow {
    pub total_runs: i32,
    pub success_count: i32,
    pub failure_count: i32,
    pub retry_count: i32,
    pub dlq_open_count: i32,
    pub p95_latency_ms: f64,
    pub total_cost_usd: f64,
    pub total_tokens: f64,
    pub version_count: i32,
}

#[derive(Debug, Clone, FromRow)]
pub struct RecentRunsAgainstVersionRow {
    pub total_runs: i32,
    pub succeeded: i32,
    pub failed: i32,
    pub running: i32,
}

#[derive(Debug, Clone, FromRow)]
pub struct WorkflowDeltaDeadLetterRow {
    pub id: String,
    pub error_json: Option<Json<Box<RawValue>>>,
    pub node_id: String,
    pub node_json: Option<Json<Box<RawValue>>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct WorkflowVersionNumberRow {
    pub id: String,
    pub dag_json: Json<Box<RawValue>>,
    pub version: i32,
}

pub async fn get_latest_workflow_health_snapshot(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
) -> Result<Option<WorkflowHealthSnapshotRow>, sqlx::Error> {
    sqlx::query_as::<_, WorkflowHealthSnapshotRow>(
        r#"
        SELECT id, version, dag_json, slo_json
        FROM workflow_versions
        WHERE org_id = $1 AND workflow_id = $2
        ORDER BY version DESC
        LIMIT 1
        "#,
    )
    .bind(org_id)
    .bind(workflow_id)
    .fetch_optional(pool)
    .await
}

pub async fn count_workflow_versions(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
) -> Result<i32, sqlx::Error> {
    sqlx::query_scalar::<_, i32>(
        r#"
        SELECT COALESCE(MAX(version), 0)::int FROM workflow_versions
        WHERE workflow_id = $1 AND org_id = $2
        "#,
    )
    .bind(workflow_id)
    .bind(org_id)
    .fetch_one(pool)
    .await
}

pub async fn query_workflow_health_signals(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
    since: DateTime<Utc>,
    before_version: Option<i32>,
    from_version: Option<i32>,
) -> Result<WorkflowHealthSignalsRow, sqlx::Error> {
    sqlx::query_as::<_, WorkflowHealthSignalsRow>(
        r#"
        WITH candidate_runs AS (
          SELECT r.id, r.status, r.created_at,
                 coalesce(
                   (SELECT wv.version FROM workflow_versions wv
                    WHERE wv.id = r.workflow_version_id AND wv.org_id = $1),
                   (SELECT count(*) FROM workflow_versions v2
                    WHERE v2.workflow_id = $2 AND v2.org_id = $1
                      AND v2.created_at <= r.created_at)
                 )::int AS effective_version
          FROM runs r
          WHERE r.org_id = $1
            AND r.created_at >= $3
            AND r.replay_mode IS NULL
            AND (r.workflow_version_id = $2
                 OR r.workflow_version_id IN (SELECT v3.id FROM workflow_versions v3
                      WHERE v3.workflow_id = $2 AND v3.org_id = $1))
        ), window_runs AS (
          SELECT id, status, created_at FROM candidate_runs
          WHERE ($4::int IS NULL OR effective_version < $4::int)
            AND ($5::int IS NULL OR effective_version >= $5::int)
        ), terminal AS (
          SELECT wr.id, wr.status, wr.created_at,
                 (SELECT min(e.created_at) FROM run_events e
                  WHERE e.run_id = wr.id AND e.type IN ('run.succeeded','run.failed','run.cancelled','run.timed_out')) AS terminal_at
          FROM window_runs wr
          WHERE wr.status IN ('succeeded','failed','cancelled','timed_out')
        )
        SELECT
          (SELECT count(*) FROM terminal)::int AS total_runs,
          (SELECT count(*) FROM terminal WHERE status = 'succeeded')::int AS success_count,
          (SELECT count(*) FROM terminal WHERE status = 'failed')::int AS failure_count,
          (SELECT count(*) FROM run_events e JOIN window_runs wr ON wr.id = e.run_id
           WHERE e.type = 'node.retry')::int AS retry_count,
          (SELECT count(*) FROM dead_letters d JOIN window_runs wr ON wr.id = d.run_id
           WHERE d.status = 'open')::int AS dlq_open_count,
          coalesce((SELECT percentile_cont(0.95) WITHIN GROUP (ORDER BY extract(epoch FROM (t.terminal_at - t.created_at)) * 1000)
           FROM terminal t WHERE t.terminal_at IS NOT NULL), -1)::float8 AS p95_latency_ms,
          coalesce((SELECT sum((u.metadata ->> 'costUsd')::float8) FROM usage_events u
           JOIN window_runs wr ON wr.id = u.run_id
           WHERE u.metadata ? 'costUsd' AND u.metadata ->> 'costUsd' != '<nil>'), 0)::float8 AS total_cost_usd,
          coalesce((SELECT sum(u.quantity) FROM usage_events u
           JOIN window_runs wr ON wr.id = u.run_id), 0)::float8 AS total_tokens,
          (SELECT count(*) FROM workflow_versions v2
           WHERE v2.workflow_id = $2 AND v2.org_id = $1)::int AS version_count
        "#,
    )
    .bind(org_id)
    .bind(workflow_id)
    .bind(since)
    .bind(before_version)
    .bind(from_version)
    .fetch_one(pool)
    .await
}

pub async fn query_recent_runs_against_workflow_version(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
    since: DateTime<Utc>,
    from_version: i32,
) -> Result<RecentRunsAgainstVersionRow, sqlx::Error> {
    sqlx::query_as::<_, RecentRunsAgainstVersionRow>(
        r#"
        WITH candidate_runs AS (
          SELECT r.status,
                 coalesce(
                   (SELECT wv.version FROM workflow_versions wv
                    WHERE wv.id = r.workflow_version_id AND wv.org_id = $1),
                   (SELECT count(*) FROM workflow_versions v2
                    WHERE v2.workflow_id = $2 AND v2.org_id = $1
                      AND v2.created_at <= r.created_at)
                 )::int AS effective_version
          FROM runs r
          WHERE r.org_id = $1
            AND r.created_at >= $3
            AND r.replay_mode IS NULL
            AND (r.workflow_version_id = $2
                 OR r.workflow_version_id IN (SELECT v3.id FROM workflow_versions v3
                      WHERE v3.workflow_id = $2 AND v3.org_id = $1))
        )
        SELECT
          count(*)::int AS total_runs,
          count(*) FILTER (WHERE status = 'succeeded')::int AS succeeded,
          count(*) FILTER (WHERE status IN ('failed', 'cancelled', 'timed_out'))::int AS failed,
          count(*) FILTER (WHERE status IN ('created', 'running', 'waiting'))::int AS running
        FROM candidate_runs
        WHERE effective_version >= $4::int
        "#,
    )
    .bind(org_id)
    .bind(workflow_id)
    .bind(since)
    .bind(from_version)
    .fetch_one(pool)
    .await
}

pub async fn list_recent_dead_letters_for_workflow_delta(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
    since: DateTime<Utc>,
    from_version: Option<i32>,
) -> Result<Vec<WorkflowDeltaDeadLetterRow>, sqlx::Error> {
    sqlx::query_as::<_, WorkflowDeltaDeadLetterRow>(
        r#"
        SELECT d.id, d.error_json, d.node_id, d.node_json
        FROM dead_letters d
        JOIN runs r ON r.id = d.run_id
        WHERE d.org_id = $1
          AND r.org_id = $1
          AND d.created_at >= $3
          AND (r.workflow_version_id = $2
               OR r.workflow_version_id IN (SELECT v3.id FROM workflow_versions v3
                    WHERE v3.workflow_id = $2 AND v3.org_id = $1))
          AND ($4::int IS NULL OR coalesce(
                (SELECT wv.version FROM workflow_versions wv
                 WHERE wv.id = r.workflow_version_id AND wv.org_id = $1),
                (SELECT count(*) FROM workflow_versions v2
                 WHERE v2.workflow_id = $2 AND v2.org_id = $1
                   AND v2.created_at <= r.created_at))::int >= $4::int)
        ORDER BY d.created_at DESC
        LIMIT 100
        "#,
    )
    .bind(org_id)
    .bind(workflow_id)
    .bind(since)
    .bind(from_version)
    .fetch_all(pool)
    .await
}

pub async fn get_workflow_version_by_number(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
    version: i32,
) -> Result<Option<WorkflowVersionNumberRow>, sqlx::Error> {
    sqlx::query_as::<_, WorkflowVersionNumberRow>(
        r#"
        SELECT wv.id, wv.dag_json, wv.version
        FROM workflow_versions wv
        JOIN workflows w ON w.id = wv.workflow_id AND w.org_id = wv.org_id
        WHERE wv.workflow_id = $1 AND wv.org_id = $2 AND wv.version = $3
          AND w.deleted_at IS NULL
        "#,
    )
    .bind(workflow_id)
    .bind(org_id)
    .bind(version)
    .fetch_optional(pool)
    .await
}
