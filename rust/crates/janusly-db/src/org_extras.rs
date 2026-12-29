use chrono::{DateTime, Utc};
use serde_json::value::RawValue;
use serde_json::Value;
use sqlx::types::Json;
use sqlx::{FromRow, PgConnection, PgPool};

use crate::workflow_meta::UpsertOrgConfig;

#[derive(Debug, Clone, FromRow)]
pub struct DeletedWorkflowRow {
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
    pub tags: Json<Value>,
    pub folder: Option<String>,
    pub buffered_trigger_count: i32,
}

#[derive(Debug, Clone, FromRow)]
pub struct PublicStatusPageRow {
    pub org_id: String,
    pub workflow_id: String,
    pub workflow_name: String,
}

#[derive(Debug, Clone, FromRow)]
pub struct StatusPageDailyStatRow {
    pub day: DateTime<Utc>,
    pub succeeded: i32,
    pub failed: i32,
}

#[derive(Debug, Clone, FromRow)]
pub struct AlertPolicyRow {
    pub id: String,
    pub org_id: String,
    pub name: String,
    pub trigger: String,
    pub parameters: Json<Box<RawValue>>,
    pub channels: Json<Box<RawValue>>,
    pub cooldown_seconds: i32,
    pub enabled: bool,
    pub created_by: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct AlertDispatchRow {
    pub id: String,
    pub org_id: String,
    pub policy_id: String,
    pub dedupe_key: String,
    pub dispatched_at: DateTime<Utc>,
    pub outcome: String,
    pub channel_results: Json<Box<RawValue>>,
    pub trigger_payload: Json<Box<RawValue>>,
    pub policy_name: Option<String>,
    pub trigger: Option<String>,
}

pub struct NewAlertPolicy<'a> {
    pub id: &'a str,
    pub org_id: &'a str,
    pub name: &'a str,
    pub trigger: &'a str,
    pub parameters: &'a Value,
    pub channels: &'a Value,
    pub cooldown_seconds: i32,
    pub enabled: bool,
    pub created_by: Option<&'a str>,
}

pub struct UpdateAlertPolicy<'a> {
    pub org_id: &'a str,
    pub id: &'a str,
    pub new_name: Option<&'a str>,
    pub new_parameters: Option<&'a Value>,
    pub new_channels: Option<&'a Value>,
    pub new_cooldown_seconds: Option<i32>,
    pub new_enabled: Option<bool>,
}

pub async fn list_deleted_workflow_rows(
    pool: &PgPool,
    org_id: &str,
    before_deleted_at: DateTime<Utc>,
    before_id: &str,
    limit: i32,
) -> Result<Vec<DeletedWorkflowRow>, sqlx::Error> {
    sqlx::query_as::<_, DeletedWorkflowRow>(
        r#"
        SELECT w.id, w.org_id, w.name, w.created_by, w.created_at, w.status,
               w.paused_reason, w.deleted_at,
               (SELECT count(*) FROM runs r
                JOIN workflow_versions wv ON wv.id = r.workflow_version_id
                WHERE r.org_id = w.org_id AND wv.workflow_id = w.id
                  AND r.replay_mode IS NULL)::int AS run_count,
               COALESCE(last_run.status, '') AS last_run_status,
               COALESCE(m.tags, '[]'::jsonb) AS tags,
               m.folder,
               (SELECT count(*) FROM trigger_events te
                WHERE te.org_id = w.org_id AND te.workflow_id = w.id
                  AND (te.status = 'buffered'
                       OR (te.status = 'backfilling'
                           AND te.backfill_claimed_at < now() - interval '5 minutes')))::int
                 AS buffered_trigger_count
        FROM workflows w
        LEFT JOIN workflow_metadata m ON m.org_id = w.org_id AND m.workflow_id = w.id
        LEFT JOIN LATERAL (
          SELECT r.status FROM runs r
          JOIN workflow_versions wv ON wv.id = r.workflow_version_id
          WHERE r.org_id = w.org_id AND wv.workflow_id = w.id
            AND r.replay_mode IS NULL
          ORDER BY r.created_at DESC, r.id DESC LIMIT 1
        ) last_run ON true
        WHERE w.org_id = $1 AND w.deleted_at IS NOT NULL
          AND (w.deleted_at, w.id) < ($2::timestamptz, $3::text)
        ORDER BY w.deleted_at DESC, w.id DESC
        LIMIT $4
        "#,
    )
    .bind(org_id)
    .bind(before_deleted_at)
    .bind(before_id)
    .bind(limit)
    .fetch_all(pool)
    .await
}

pub async fn get_workflow_status_page(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
) -> Result<Option<DateTime<Utc>>, sqlx::Error> {
    sqlx::query_scalar(
        r#"
        SELECT created_at FROM workflow_status_pages
        WHERE org_id = $1 AND workflow_id = $2
        "#,
    )
    .bind(org_id)
    .bind(workflow_id)
    .fetch_optional(pool)
    .await
}

pub async fn upsert_workflow_status_page(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
    token_digest: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
        INSERT INTO workflow_status_pages (org_id, workflow_id, token_digest)
        VALUES ($1, $2, $3)
        ON CONFLICT (org_id, workflow_id)
        DO UPDATE SET token_digest = EXCLUDED.token_digest, created_at = now()
        "#,
    )
    .bind(org_id)
    .bind(workflow_id)
    .bind(token_digest)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn delete_workflow_status_page(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        r#"
        DELETE FROM workflow_status_pages WHERE org_id = $1 AND workflow_id = $2
        "#,
    )
    .bind(org_id)
    .bind(workflow_id)
    .execute(pool)
    .await?;
    Ok(res.rows_affected())
}

pub async fn find_workflow_status_page_by_token_digest(
    pool: &PgPool,
    token_digest: &str,
) -> Result<Option<PublicStatusPageRow>, sqlx::Error> {
    sqlx::query_as::<_, PublicStatusPageRow>(
        r#"
        SELECT sp.org_id, sp.workflow_id, w.name AS workflow_name
        FROM workflow_status_pages sp
        JOIN workflows w ON w.org_id = sp.org_id AND w.id = sp.workflow_id
        WHERE sp.token_digest = $1 AND w.deleted_at IS NULL
        "#,
    )
    .bind(token_digest)
    .fetch_optional(pool)
    .await
}

pub async fn list_status_page_daily_stats(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
) -> Result<Vec<StatusPageDailyStatRow>, sqlx::Error> {
    sqlx::query_as::<_, StatusPageDailyStatRow>(
        r#"
        WITH days AS (
          SELECT generate_series(
            date_trunc('day', now()) - interval '6 days',
            date_trunc('day', now()),
            interval '1 day'
          )::timestamptz AS day
        ), counts AS (
          SELECT date_trunc('day', r.created_at)::timestamptz AS day,
                 count(*) FILTER (WHERE r.status = 'succeeded')::int AS succeeded,
                 count(*) FILTER (WHERE r.status = 'failed')::int AS failed
          FROM runs r
          JOIN workflow_versions wv
            ON wv.org_id = r.org_id AND wv.id = r.workflow_version_id
          WHERE r.org_id = $1 AND wv.workflow_id = $2 AND r.replay_mode IS NULL
            AND r.status IN ('succeeded', 'failed')
            AND r.created_at >= date_trunc('day', now()) - interval '6 days'
          GROUP BY 1
        )
        SELECT days.day,
               coalesce(counts.succeeded, 0)::int AS succeeded,
               coalesce(counts.failed, 0)::int AS failed
        FROM days
        LEFT JOIN counts USING (day)
        ORDER BY days.day
        "#,
    )
    .bind(org_id)
    .bind(workflow_id)
    .fetch_all(pool)
    .await
}

pub async fn get_status_page_last_success(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
) -> Result<Option<DateTime<Utc>>, sqlx::Error> {
    sqlx::query_scalar(
        r#"
        SELECT max(r.created_at)::timestamptz AS last_success
        FROM runs r
        JOIN workflow_versions wv ON wv.id = r.workflow_version_id
        WHERE r.org_id = $1 AND wv.workflow_id = $2 AND r.replay_mode IS NULL
          AND r.status = 'succeeded'
        "#,
    )
    .bind(org_id)
    .bind(workflow_id)
    .fetch_one(pool)
    .await
}

/// Shared PostgreSQL advisory lock matching Go's `AcquireRunCompletionLock`.
pub async fn acquire_advisory_lock_tx(
    conn: &mut PgConnection,
    key: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1::text, 0))")
        .bind(key)
        .execute(conn)
        .await?;
    Ok(())
}

pub async fn get_org_config_value_tx(
    conn: &mut PgConnection,
    org_id: &str,
    key: &str,
) -> Result<Option<Json<Value>>, sqlx::Error> {
    sqlx::query_scalar(
        r#"
        SELECT value_json FROM org_configs WHERE org_id = $1 AND key = $2
        "#,
    )
    .bind(org_id)
    .bind(key)
    .fetch_optional(conn)
    .await
}

pub async fn upsert_org_config_value_tx(
    conn: &mut PgConnection,
    params: UpsertOrgConfig<'_>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
        INSERT INTO org_configs (id, org_id, key, value_json, category, description, value_type, updated_by, updated_at)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, now())
        ON CONFLICT (org_id, key)
        DO UPDATE SET value_json = EXCLUDED.value_json, updated_by = EXCLUDED.updated_by, updated_at = now()
        "#,
    )
    .bind(params.id)
    .bind(params.org_id)
    .bind(params.key)
    .bind(Json(params.value_json))
    .bind(params.category)
    .bind(params.description)
    .bind(params.value_type)
    .bind(params.updated_by)
    .execute(conn)
    .await?;
    Ok(())
}

pub async fn list_alert_policies(
    pool: &PgPool,
    org_id: &str,
) -> Result<Vec<AlertPolicyRow>, sqlx::Error> {
    sqlx::query_as::<_, AlertPolicyRow>(
        r#"
        SELECT id, org_id, name, trigger, parameters, channels,
               cooldown_seconds, enabled, created_by, created_at, updated_at
        FROM alert_policies
        WHERE org_id = $1
        ORDER BY created_at DESC, id DESC
        LIMIT 200
        "#,
    )
    .bind(org_id)
    .fetch_all(pool)
    .await
}

pub async fn get_alert_policy(
    pool: &PgPool,
    org_id: &str,
    id: &str,
) -> Result<Option<AlertPolicyRow>, sqlx::Error> {
    sqlx::query_as::<_, AlertPolicyRow>(
        r#"
        SELECT id, org_id, name, trigger, parameters, channels,
               cooldown_seconds, enabled, created_by, created_at, updated_at
        FROM alert_policies
        WHERE org_id = $1 AND id = $2
        "#,
    )
    .bind(org_id)
    .bind(id)
    .fetch_optional(pool)
    .await
}

pub async fn insert_alert_policy(
    pool: &PgPool,
    p: NewAlertPolicy<'_>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
        INSERT INTO alert_policies (id, org_id, name, trigger, parameters, channels, cooldown_seconds, enabled, created_by)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
        "#,
    )
    .bind(p.id)
    .bind(p.org_id)
    .bind(p.name)
    .bind(p.trigger)
    .bind(Json(p.parameters))
    .bind(Json(p.channels))
    .bind(p.cooldown_seconds)
    .bind(p.enabled)
    .bind(p.created_by)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn update_alert_policy(
    pool: &PgPool,
    p: UpdateAlertPolicy<'_>,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        r#"
        UPDATE alert_policies
        SET name = COALESCE($3, name),
            parameters = COALESCE($4, parameters),
            channels = COALESCE($5, channels),
            cooldown_seconds = COALESCE($6, cooldown_seconds),
            enabled = COALESCE($7, enabled),
            updated_at = now()
        WHERE org_id = $1 AND id = $2
        "#,
    )
    .bind(p.org_id)
    .bind(p.id)
    .bind(p.new_name)
    .bind(p.new_parameters.map(Json))
    .bind(p.new_channels.map(Json))
    .bind(p.new_cooldown_seconds)
    .bind(p.new_enabled)
    .execute(pool)
    .await?;
    Ok(res.rows_affected())
}

pub async fn delete_alert_policy(
    pool: &PgPool,
    org_id: &str,
    id: &str,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        r#"
        DELETE FROM alert_policies WHERE org_id = $1 AND id = $2
        "#,
    )
    .bind(org_id)
    .bind(id)
    .execute(pool)
    .await?;
    Ok(res.rows_affected())
}

pub async fn list_recent_alert_dispatches(
    pool: &PgPool,
    org_id: &str,
    cursor: Option<DateTime<Utc>>,
    limit: i32,
) -> Result<Vec<AlertDispatchRow>, sqlx::Error> {
    sqlx::query_as::<_, AlertDispatchRow>(
        r#"
        SELECT d.id, d.org_id, d.policy_id, d.dedupe_key, d.dispatched_at,
               d.outcome, d.channel_results, d.trigger_payload,
               p.name AS policy_name, p.trigger
        FROM alert_dispatches d
        LEFT JOIN alert_policies p ON p.org_id = d.org_id AND p.id = d.policy_id
        WHERE d.org_id = $1 AND ($2::timestamptz IS NULL OR d.dispatched_at < $2)
        ORDER BY d.dispatched_at DESC, d.id DESC
        LIMIT $3
        "#,
    )
    .bind(org_id)
    .bind(cursor)
    .bind(limit)
    .fetch_all(pool)
    .await
}
