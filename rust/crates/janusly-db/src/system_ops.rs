use chrono::{DateTime, Utc};
use serde_json::value::RawValue;
use sqlx::types::Json;
use sqlx::{FromRow, PgPool, Postgres, Transaction};

#[derive(Debug, Clone, FromRow)]
pub struct QueueHealthRow {
    pub waiting: i32,
    pub active: i32,
    pub oldest_eligible_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct WorkerInstanceRow {
    pub instance_id: String,
    pub started_at: DateTime<Utc>,
    pub last_seen_at: DateTime<Utc>,
    pub worker_concurrency: i32,
    pub build_commit: Option<String>,
}

#[derive(Debug, Clone, FromRow)]
pub struct OpenDeadLetterClusterMemberRow {
    pub id: String,
    pub run_id: String,
    pub node_id: String,
    pub error_json: Option<Json<Box<RawValue>>>,
    pub created_at: DateTime<Utc>,
    pub node_json: Option<Json<Box<RawValue>>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct RecoveryItemLinkRow {
    pub id: String,
    pub status: String,
}

#[derive(Debug, Clone, FromRow)]
pub struct WorkflowTriggerEventRow {
    pub id: String,
    pub org_id: String,
    pub trigger_type: String,
    pub workflow_id: Option<String>,
    pub workflow_version_id: Option<String>,
    pub node_id: String,
    pub status: String,
    pub run_id: Option<String>,
    pub payload_json: Option<Json<Box<RawValue>>>,
    pub skipped_reason: Option<String>,
    pub created_at: Option<DateTime<Utc>>,
}

pub async fn query_queue_health(pool: &PgPool) -> Result<QueueHealthRow, sqlx::Error> {
    sqlx::query_as::<_, QueueHealthRow>(
        r#"
        WITH eligible AS (
          SELECT rn.id, rn.enqueued_at AS eligible_at
          FROM run_nodes rn
          JOIN runs r ON r.id = rn.run_id
          LEFT JOIN run_wakeups w ON w.run_node_id = rn.id
          WHERE rn.status = 'queued' AND r.status = 'running'
            AND rn.enqueued_at <= now()
            AND (w.wake_at IS NULL OR w.wake_at <= now())
        )
        SELECT
          (SELECT count(*) FROM eligible)::int AS waiting,
          (SELECT count(*) FROM run_nodes WHERE status = 'running')::int AS active,
          (SELECT min(eligible_at) FROM eligible) AS oldest_eligible_at
        "#,
    )
    .fetch_one(pool)
    .await
}

/// Open run-node rows by state, zero included. Each literal status has its own
/// partial index, which a grouped scan would not use. A queued step that waits
/// for its next attempt is `retry_backoff`: no worker may take it yet.
pub async fn count_open_run_nodes(pool: &PgPool) -> Result<Vec<(String, i64)>, sqlx::Error> {
    sqlx::query_as(
        r#"
        SELECT 'pending', count(*) FROM run_nodes WHERE status = 'pending'
        UNION ALL
        SELECT s.state, coalesce(q.total, 0)
        FROM (VALUES ('queued'), ('retry_backoff')) AS s(state)
        LEFT JOIN (
          SELECT CASE
                   WHEN rn.enqueued_at <= now() AND (w.wake_at IS NULL OR w.wake_at <= now())
                   THEN 'queued' ELSE 'retry_backoff'
                 END AS state,
                 count(*) AS total
          FROM run_nodes rn
          JOIN runs r ON r.id = rn.run_id
          LEFT JOIN run_wakeups w ON w.run_node_id = rn.id
          WHERE rn.status = 'queued' AND r.status = 'running'
          GROUP BY 1
        ) q USING (state)
        UNION ALL
        SELECT 'running', count(*) FROM run_nodes WHERE status = 'running'
        UNION ALL
        SELECT 'waiting', count(*) FROM run_nodes WHERE status = 'waiting'
        "#,
    )
    .fetch_all(pool)
    .await
}

/// Production dead letters by status, zero included.
pub async fn count_dead_letters(pool: &PgPool) -> Result<Vec<(String, i64)>, sqlx::Error> {
    sqlx::query_as(
        r#"
        SELECT s.status, coalesce(dl.total, 0)
        FROM unnest(ARRAY['open', 'replayed', 'resolved']) AS s(status)
        LEFT JOIN (
          SELECT status, count(*) AS total
          FROM dead_letters
          WHERE replay_mode IS NULL
          GROUP BY status
        ) dl USING (status)
        "#,
    )
    .fetch_all(pool)
    .await
}

pub async fn list_worker_instances(pool: &PgPool) -> Result<Vec<WorkerInstanceRow>, sqlx::Error> {
    sqlx::query_as::<_, WorkerInstanceRow>(
        r#"
        SELECT instance_id, started_at, last_seen_at, worker_concurrency, build_commit
        FROM worker_instances
        ORDER BY started_at
        "#,
    )
    .fetch_all(pool)
    .await
}

pub async fn list_open_dead_letter_cluster_members(
    pool: &PgPool,
    org_id: &str,
    since: DateTime<Utc>,
) -> Result<Vec<OpenDeadLetterClusterMemberRow>, sqlx::Error> {
    sqlx::query_as::<_, OpenDeadLetterClusterMemberRow>(
        r#"
        SELECT dl.id, dl.run_id, dl.node_id, dl.error_json, dl.created_at, dl.node_json
        FROM dead_letters dl
        WHERE dl.org_id = $1 AND dl.created_at >= $2 AND dl.status = 'open'
          AND dl.replay_mode IS NULL
        ORDER BY dl.created_at DESC
        LIMIT 500
        "#,
    )
    .bind(org_id)
    .bind(since)
    .fetch_all(pool)
    .await
}

pub async fn mark_dead_letter_resolved_tx(
    tx: &mut Transaction<'_, Postgres>,
    org_id: &str,
    id: &str,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        r#"
        UPDATE dead_letters SET status = 'resolved' WHERE org_id = $1 AND id = $2
        "#,
    )
    .bind(org_id)
    .bind(id)
    .execute(&mut **tx)
    .await?;
    Ok(res.rows_affected())
}

pub async fn mark_dead_letters_resolved_tx(
    tx: &mut Transaction<'_, Postgres>,
    org_id: &str,
    ids: &[String],
) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar::<_, String>(
        r#"
        UPDATE dead_letters SET status = 'resolved'
        WHERE org_id = $1 AND id = ANY($2::text[])
        RETURNING id
        "#,
    )
    .bind(org_id)
    .bind(ids)
    .fetch_all(&mut **tx)
    .await
}

pub async fn get_recovery_item_for_dead_letter(
    pool: &PgPool,
    org_id: &str,
    dead_letter_id: &str,
) -> Result<Option<RecoveryItemLinkRow>, sqlx::Error> {
    sqlx::query_as::<_, RecoveryItemLinkRow>(
        r#"
        SELECT id, status FROM recovery_items WHERE org_id = $1 AND dead_letter_id = $2
        "#,
    )
    .bind(org_id)
    .bind(dead_letter_id)
    .fetch_optional(pool)
    .await
}

pub async fn workflow_exists(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
) -> Result<bool, sqlx::Error> {
    let found = sqlx::query_scalar::<_, String>(
        r#"
        SELECT id
        FROM workflows
        WHERE id = $1 AND org_id = $2 AND deleted_at IS NULL
        "#,
    )
    .bind(workflow_id)
    .bind(org_id)
    .fetch_optional(pool)
    .await?;
    Ok(found.is_some())
}

pub async fn list_workflow_trigger_events(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
    limit: i32,
) -> Result<Vec<WorkflowTriggerEventRow>, sqlx::Error> {
    sqlx::query_as::<_, WorkflowTriggerEventRow>(
        r#"
        SELECT id, org_id, trigger_type, workflow_id, workflow_version_id, node_id,
               status, run_id, payload_json, skipped_reason, created_at
        FROM trigger_events
        WHERE org_id = $1 AND workflow_id = $2
        ORDER BY created_at DESC, id DESC
        LIMIT $3
        "#,
    )
    .bind(org_id)
    .bind(workflow_id)
    .bind(limit)
    .fetch_all(pool)
    .await
}
