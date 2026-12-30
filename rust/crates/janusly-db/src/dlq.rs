use chrono::{DateTime, Utc};
use serde_json::value::RawValue;
use sqlx::types::Json;
use sqlx::{FromRow, PgPool};

#[derive(Debug, Clone, FromRow)]
pub struct DeadLetterSummaryRow {
    pub id: String,
    pub org_id: String,
    pub run_id: String,
    pub node_id: String,
    pub attempt: i32,
    pub error_json: Json<Box<RawValue>>,
    pub status: String,
    pub replayed_at: Option<DateTime<Utc>>,
    pub created_at: Option<DateTime<Utc>>,
    pub node_type: Option<String>,
    pub workflow_name: String,
    pub recovery_id: Option<String>,
    pub recovery_owner: Option<String>,
    pub recovery_severity: String,
    pub recovery_status: String,
    pub recovery_sla_target_at: Option<DateTime<Utc>>,
    pub recovery_resolution_reason: Option<String>,
    pub recovery_comments: Option<Json<Box<RawValue>>>,
    pub recovery_workflow_id: Option<String>,
    pub recovery_metadata_workflow_id: Option<String>,
    pub recovery_occurrence_count: i32,
    pub recovery_last_occurred_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct DeadLetterStatusCountRow {
    pub status: String,
    pub count: i64,
}

pub async fn list_dead_letter_summaries(
    pool: &PgPool,
    org_id: &str,
    filter_status: Option<&str>,
    filter_node_id: Option<&str>,
    filter_workflow_id: Option<&str>,
    page_limit: i32,
) -> Result<Vec<DeadLetterSummaryRow>, sqlx::Error> {
    sqlx::query_as::<_, DeadLetterSummaryRow>(
        r#"
        SELECT dl.id, dl.org_id, dl.run_id, dl.node_id, dl.attempt, dl.error_json,
               dl.status, dl.replayed_at, dl.created_at,
               dl.node_json->>'type' AS node_type,
               coalesce((dl.workflow_json->>'name')::text, '') AS workflow_name,
               ri.id AS recovery_id, ri.owner AS recovery_owner,
               coalesce(ri.severity, '') AS recovery_severity,
               coalesce(ri.status, '') AS recovery_status,
               ri.sla_target_at AS recovery_sla_target_at,
               ri.resolution_reason AS recovery_resolution_reason,
               ri.comments AS recovery_comments,
               ri.workflow_id AS recovery_workflow_id,
               wm.workflow_id AS recovery_metadata_workflow_id,
               coalesce(ri.occurrence_count, 0)::int AS recovery_occurrence_count,
               ri.last_occurred_at AS recovery_last_occurred_at
        FROM dead_letters dl
        LEFT JOIN runs r ON r.id = dl.run_id
        LEFT JOIN workflow_versions wv ON wv.id = r.workflow_version_id
        LEFT JOIN recovery_items ri ON ri.org_id = dl.org_id AND ri.dead_letter_id = dl.id
        LEFT JOIN workflow_metadata wm ON wm.org_id = ri.org_id AND wm.workflow_id = ri.workflow_id
        WHERE dl.org_id = $1
          AND dl.replay_mode IS NULL
          AND ($2::text IS NULL OR dl.status = $2::text)
          AND ($3::text IS NULL OR dl.node_id = $3::text)
          AND ($4::text IS NULL
               OR wv.workflow_id = $4::text
               OR (wv.id IS NULL AND coalesce(
                     nullif(r.input_json->'workflow'->>'id', ''),
                     r.workflow_version_id
                   ) = $4::text))
        ORDER BY dl.created_at DESC, dl.id DESC
        LIMIT $5
        "#,
    )
    .bind(org_id)
    .bind(filter_status)
    .bind(filter_node_id)
    .bind(filter_workflow_id)
    .bind(page_limit)
    .fetch_all(pool)
    .await
}

pub async fn count_dead_letters_by_status(
    pool: &PgPool,
    org_id: &str,
) -> Result<Vec<DeadLetterStatusCountRow>, sqlx::Error> {
    sqlx::query_as::<_, DeadLetterStatusCountRow>(
        r#"
        SELECT status, count(*) AS count
        FROM dead_letters
        WHERE org_id = $1
          AND replay_mode IS NULL
        GROUP BY status
        "#,
    )
    .bind(org_id)
    .fetch_all(pool)
    .await
}
