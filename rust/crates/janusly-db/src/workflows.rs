use chrono::{DateTime, Utc};
use serde_json::value::RawValue;
use sqlx::types::Json;
use sqlx::{FromRow, PgPool};

#[derive(Debug, Clone, FromRow)]
pub struct WorkflowRow {
    pub id: String,
    pub org_id: String,
    pub name: String,
    pub created_by: Option<String>,
    pub created_at: Option<DateTime<Utc>>,
    pub status: String,
    pub paused_reason: Option<String>,
    pub deleted_at: Option<DateTime<Utc>>,
    pub run_count: i32,
    pub last_run_status: String,
    pub last_run_at: Option<DateTime<Utc>>,
    pub tags: Json<Box<RawValue>>,
    pub folder: Option<String>,
    pub buffered_trigger_count: i32,
    pub open_failure_count: i32,
    pub current_version: i32,
    pub rollout_status: String,
    pub rollout_traffic_percent: i32,
    pub rollout_baseline_version: i32,
    pub rollout_canary_version: i32,
}

#[derive(Debug, Clone, FromRow)]
pub struct WorkflowVersionRow {
    pub id: String,
    pub org_id: String,
    pub workflow_id: String,
    pub version: i32,
    pub dag_json: Json<Box<RawValue>>,
    pub upstream_health_sources: Option<Json<Box<RawValue>>>,
    pub created_by: Option<String>,
    pub created_at: Option<DateTime<Utc>>,
    pub source: String,
}

#[derive(Debug, Clone, FromRow)]
pub struct WorkflowVersionSnapshotRow {
    pub id: String,
    pub workflow_id: String,
    pub version: i32,
    pub dag_json: Json<Box<RawValue>>,
}

pub struct ListWorkflowsParams<'a> {
    pub org_id: &'a str,
    pub page_limit: i32,
    pub before_created_at: DateTime<Utc>,
    pub before_id: &'a str,
    pub tags: &'a [String],
    pub folder: Option<&'a str>,
    pub search_pattern: Option<&'a str>,
}

pub async fn list_workflow_rows(
    pool: &PgPool,
    params: ListWorkflowsParams<'_>,
) -> Result<Vec<WorkflowRow>, sqlx::Error> {
    let tags_json = serde_json::to_value(params.tags).unwrap_or_else(|_| serde_json::json!([]));
    sqlx::query_as::<_, WorkflowRow>(
        r#"
        WITH open_failures AS (
          SELECT coalesce(wv.workflow_id, r.workflow_id, r.workflow_version_id) AS workflow_id, count(*)::int AS open_count
          FROM dead_letters dl
          JOIN runs r ON r.org_id = dl.org_id AND r.id = dl.run_id
          LEFT JOIN workflow_versions wv ON wv.org_id = dl.org_id AND wv.id = r.workflow_version_id
          WHERE dl.org_id = $1 AND dl.status = 'open' AND dl.replay_mode IS NULL
          GROUP BY 1
        )
        SELECT w.id, w.org_id, w.name, w.created_by, w.created_at, w.status,
               w.paused_reason, w.deleted_at,
               (SELECT count(*) FROM runs r
                JOIN workflow_versions wv ON wv.id = r.workflow_version_id
                WHERE r.org_id = w.org_id AND wv.workflow_id = w.id
                  AND r.replay_mode IS NULL)::int AS run_count,
               COALESCE(last_run.status, '') AS last_run_status,
               last_run.created_at AS last_run_at,
               COALESCE(m.tags, '[]'::jsonb) AS tags,
               m.folder,
               (SELECT count(*) FROM trigger_events te
                WHERE te.org_id = w.org_id AND te.workflow_id = w.id
                  AND (te.status = 'buffered'
                       OR (te.status = 'backfilling'
                           AND te.backfill_claimed_at < now() - interval '5 minutes')))::int
                 AS buffered_trigger_count,
               COALESCE(open_failures.open_count, 0)::int AS open_failure_count,
               (SELECT COALESCE(max(wv.version), 0) FROM workflow_versions wv
                WHERE wv.org_id = w.org_id AND wv.workflow_id = w.id)::int
                 AS current_version,
               COALESCE(rollout.status, '') AS rollout_status,
               COALESCE(rollout.traffic_percent, 0)::int AS rollout_traffic_percent,
               COALESCE(rollout.baseline_version, 0)::int AS rollout_baseline_version,
               COALESCE(rollout.canary_version, 0)::int AS rollout_canary_version
        FROM workflows w
        LEFT JOIN workflow_metadata m ON m.org_id = w.org_id AND m.workflow_id = w.id
        LEFT JOIN open_failures ON open_failures.workflow_id = w.id
        LEFT JOIN LATERAL (
          SELECT r.status, r.created_at FROM runs r
          JOIN workflow_versions wv ON wv.id = r.workflow_version_id
          WHERE r.org_id = w.org_id AND wv.workflow_id = w.id
            AND r.replay_mode IS NULL
          ORDER BY r.created_at DESC, r.id DESC LIMIT 1
        ) last_run ON true
        LEFT JOIN LATERAL (
          SELECT wr.status, wr.traffic_percent, bv.version AS baseline_version, cv.version AS canary_version
          FROM workflow_rollouts wr
          JOIN workflow_versions bv ON bv.org_id = wr.org_id AND bv.id = wr.baseline_version_id
          JOIN workflow_versions cv ON cv.org_id = wr.org_id AND cv.id = wr.canary_version_id
          WHERE wr.org_id = w.org_id AND wr.workflow_id = w.id
          ORDER BY CASE WHEN wr.status = 'active' THEN 0 ELSE 1 END, wr.created_at DESC, wr.id DESC
          LIMIT 1
        ) rollout ON true
        WHERE w.org_id = $1 AND w.deleted_at IS NULL
          AND (w.created_at, w.id) < ($2::timestamptz, $3::text)
          AND (COALESCE($4::jsonb, '[]'::jsonb) = '[]'::jsonb
               OR COALESCE(m.tags, '[]'::jsonb) @> $4::jsonb)
          AND ($5::text IS NULL OR m.folder = $5::text)
          AND ($6::text IS NULL
               OR (w.name || chr(31) || w.id) ILIKE $6::text ESCAPE '\')
        ORDER BY w.created_at DESC, w.id DESC
        LIMIT $7
        "#,
    )
    .bind(params.org_id)
    .bind(params.before_created_at)
    .bind(params.before_id)
    .bind(Json(tags_json))
    .bind(params.folder)
    .bind(params.search_pattern)
    .bind(params.page_limit)
    .fetch_all(pool)
    .await
}

pub async fn workflow_exists_active(
    pool: &PgPool,
    workflow_id: &str,
    org_id: &str,
) -> Result<bool, sqlx::Error> {
    let row = sqlx::query_scalar::<_, String>(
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
    Ok(row.is_some())
}

pub async fn get_latest_workflow_version(
    pool: &PgPool,
    workflow_id: &str,
    org_id: &str,
) -> Result<Option<WorkflowVersionRow>, sqlx::Error> {
    sqlx::query_as::<_, WorkflowVersionRow>(
        r#"
        SELECT id, org_id, workflow_id, version, dag_json, upstream_health_sources,
               created_by, created_at, source
        FROM workflow_versions
        WHERE workflow_id = $1 AND org_id = $2
        ORDER BY version DESC
        LIMIT 1
        "#,
    )
    .bind(workflow_id)
    .bind(org_id)
    .fetch_optional(pool)
    .await
}

pub async fn list_workflow_versions(
    pool: &PgPool,
    workflow_id: &str,
    org_id: &str,
    before_version: Option<i32>,
    exact_version: Option<i32>,
    page_limit: i32,
) -> Result<Vec<WorkflowVersionRow>, sqlx::Error> {
    sqlx::query_as::<_, WorkflowVersionRow>(
        r#"
        SELECT id, org_id, workflow_id, version, dag_json, upstream_health_sources,
               created_by, created_at, source
        FROM workflow_versions
        WHERE workflow_id = $1 AND org_id = $2
          AND ($3::int IS NULL OR version < $3::int)
          AND ($4::int IS NULL OR version = $4::int)
        ORDER BY version DESC
        LIMIT $5
        "#,
    )
    .bind(workflow_id)
    .bind(org_id)
    .bind(before_version)
    .bind(exact_version)
    .bind(page_limit)
    .fetch_all(pool)
    .await
}

pub async fn get_workflow_version_by_id(
    pool: &PgPool,
    version_id: &str,
    org_id: &str,
    workflow_id: &str,
) -> Result<Option<WorkflowVersionSnapshotRow>, sqlx::Error> {
    sqlx::query_as::<_, WorkflowVersionSnapshotRow>(
        r#"
        SELECT id, workflow_id, version, dag_json
        FROM workflow_versions
        WHERE id = $1 AND org_id = $2 AND workflow_id = $3
        "#,
    )
    .bind(version_id)
    .bind(org_id)
    .bind(workflow_id)
    .fetch_optional(pool)
    .await
}
