use chrono::{DateTime, Utc};
use sqlx::{FromRow, PgPool, Postgres, Transaction};

#[derive(Debug, Clone, FromRow)]
pub struct ScheduleFireHistoryRow {
    pub created_at: Option<DateTime<Utc>>,
    pub status: String,
}

#[derive(Debug, Clone, FromRow)]
pub struct ScheduleEntryRow {
    pub node_id: String,
    pub cron_expression: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, FromRow)]
pub struct WorkflowIngestStateRow {
    pub status: String,
    pub deleted_at: Option<DateTime<Utc>>,
}

pub async fn list_schedule_fire_history(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
    since: DateTime<Utc>,
) -> Result<Vec<ScheduleFireHistoryRow>, sqlx::Error> {
    sqlx::query_as::<_, ScheduleFireHistoryRow>(
        r#"
        SELECT r.created_at, r.status
        FROM runs r
        WHERE r.org_id = $1::text
          AND r.workflow_id = $2::text
          AND r.trigger_kind = 'schedule'
          AND r.created_at >= $3
        ORDER BY r.created_at DESC
        LIMIT 5000
        "#,
    )
    .bind(org_id)
    .bind(workflow_id)
    .bind(since)
    .fetch_all(pool)
    .await
}

pub async fn list_schedule_entries_for_workflow(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
) -> Result<Vec<ScheduleEntryRow>, sqlx::Error> {
    sqlx::query_as::<_, ScheduleEntryRow>(
        r#"
        SELECT node_id, cron_expression, enabled
        FROM schedule_entries
        WHERE org_id = $1 AND workflow_id = $2
        ORDER BY node_id
        "#,
    )
    .bind(org_id)
    .bind(workflow_id)
    .fetch_all(pool)
    .await
}

pub async fn get_workflow_ingest_state(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
) -> Result<Option<WorkflowIngestStateRow>, sqlx::Error> {
    sqlx::query_as::<_, WorkflowIngestStateRow>(
        r#"
        SELECT status, deleted_at
        FROM workflows
        WHERE org_id = $1 AND id = $2
        "#,
    )
    .bind(org_id)
    .bind(workflow_id)
    .fetch_optional(pool)
    .await
}

// Keep Transaction import used when schedule mutations land.
#[allow(dead_code)]
fn _tx_marker(_: &Transaction<'_, Postgres>) {}
