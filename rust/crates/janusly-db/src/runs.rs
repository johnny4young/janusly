use chrono::{DateTime, Utc};
use serde_json::value::RawValue;
use sqlx::types::Json;
use sqlx::{FromRow, PgPool};

#[derive(Debug, Clone, FromRow)]
pub struct RunRow {
    pub id: String,
    pub org_id: String,
    pub workflow_version_id: String,
    pub status: String,
    pub input_json: Option<Json<Box<RawValue>>>,
    pub output_json: Option<Json<Box<RawValue>>>,
    pub parent_run_id: Option<String>,
    pub parent_node_id: Option<String>,
    pub replay_mode: Option<String>,
    pub created_by: Option<String>,
    pub created_at: Option<DateTime<Utc>>,
    pub outcome_status: Option<String>,
    pub semantic_violation_count: i32,
    pub validation_evidence_level: Option<String>,
    pub trace_id: Option<String>,
}

#[derive(Debug, Clone, FromRow)]
pub struct RunNodeRow {
    pub id: String,
    pub run_id: String,
    pub node_id: String,
    pub status: String,
    pub state_json: Option<Json<Box<RawValue>>>,
    pub attempts: Option<i32>,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
    pub error_json: Option<Json<Box<RawValue>>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct RunEventRow {
    pub id: String,
    pub run_id: String,
    pub node_id: Option<String>,
    pub r#type: String,
    pub payload: Option<Json<Box<RawValue>>>,
    pub created_at: Option<DateTime<Utc>>,
    pub actor: String,
}

#[derive(Debug, Clone, FromRow)]
pub struct RunEventSeqRow {
    pub id: String,
    pub run_id: String,
    pub node_id: Option<String>,
    pub r#type: String,
    pub payload: Option<Json<Box<RawValue>>>,
    pub created_at: Option<DateTime<Utc>>,
    pub seq: i64,
    pub actor: String,
}

#[derive(Debug, Clone, FromRow)]
pub struct RunOwnerRow {
    pub org_id: String,
    pub status: String,
}

#[derive(Debug, Clone, FromRow)]
pub struct RunSummaryRow {
    pub id: String,
    pub org_id: String,
    pub workflow_version_id: String,
    pub status: String,
    pub outcome_status: Option<String>,
    pub semantic_violation_count: i32,
    pub validation_evidence_level: Option<String>,
    pub output_json: Option<Json<Box<RawValue>>>,
    pub parent_run_id: Option<String>,
    pub parent_node_id: Option<String>,
    pub replay_mode: Option<String>,
    pub created_by: Option<String>,
    pub created_at: Option<DateTime<Utc>>,
    pub trace_id: Option<String>,
    pub workflow_id: String,
    pub workflow_name: String,
    pub has_waiting_nodes: bool,
}

pub async fn get_run(
    pool: &PgPool,
    run_id: &str,
    org_id: &str,
) -> Result<Option<RunRow>, sqlx::Error> {
    sqlx::query_as::<_, RunRow>(
        r#"
        SELECT id, org_id, workflow_version_id, status, input_json, output_json,
               parent_run_id, parent_node_id, replay_mode, created_by, created_at,
               outcome_status, semantic_violation_count, validation_evidence_level, trace_id
        FROM runs
        WHERE id = $1 AND org_id = $2
        "#,
    )
    .bind(run_id)
    .bind(org_id)
    .fetch_optional(pool)
    .await
}

pub async fn list_run_nodes_for_org(
    pool: &PgPool,
    run_id: &str,
    org_id: &str,
) -> Result<Vec<RunNodeRow>, sqlx::Error> {
    sqlx::query_as::<_, RunNodeRow>(
        r#"
        SELECT id, run_id, node_id, status, state_json, attempts, started_at,
               finished_at, error_json
        FROM run_nodes
        WHERE run_id = $1 AND org_id = $2
        ORDER BY id
        "#,
    )
    .bind(run_id)
    .bind(org_id)
    .fetch_all(pool)
    .await
}

pub async fn list_run_events_for_org(
    pool: &PgPool,
    run_id: &str,
    org_id: &str,
    before_created_at: DateTime<Utc>,
    before_id: &str,
    page_limit: i32,
) -> Result<Vec<RunEventRow>, sqlx::Error> {
    sqlx::query_as::<_, RunEventRow>(
        r#"
        SELECT id, run_id, node_id, type, payload, created_at, actor
        FROM run_events
        WHERE run_id = $1 AND org_id = $2
          AND (created_at, id) < ($3::timestamptz, $4::text)
        ORDER BY created_at DESC, id DESC
        LIMIT $5
        "#,
    )
    .bind(run_id)
    .bind(org_id)
    .bind(before_created_at)
    .bind(before_id)
    .bind(page_limit)
    .fetch_all(pool)
    .await
}

pub async fn list_run_summaries(
    pool: &PgPool,
    org_id: &str,
    before_created_at: DateTime<Utc>,
    before_id: &str,
    filter_workflow_id: Option<&str>,
    filter_status: Option<&str>,
    page_limit: i32,
) -> Result<Vec<RunSummaryRow>, sqlx::Error> {
    sqlx::query_as::<_, RunSummaryRow>(
        r#"
        SELECT r.id, r.org_id, r.workflow_version_id, r.status,
               r.outcome_status, r.semantic_violation_count,
               r.validation_evidence_level, r.output_json,
               r.parent_run_id, r.parent_node_id, r.replay_mode, r.created_by,
               r.created_at, r.trace_id,
               coalesce(r.workflow_id, r.workflow_version_id) AS workflow_id,
               coalesce(w.name, r.input_json->'workflow'->>'name', '') AS workflow_name,
               EXISTS (
                 SELECT 1 FROM run_nodes rn
                 WHERE rn.run_id = r.id AND rn.status = 'waiting'
               ) AS has_waiting_nodes
        FROM runs r
        LEFT JOIN workflows w ON w.id = r.workflow_id AND w.org_id = r.org_id
        WHERE r.org_id = $1
          AND (r.created_at, r.id) < ($2::timestamptz, $3::text)
          AND ($4::text IS NULL OR r.workflow_id = $4::text)
          AND ($5::text IS NULL OR r.status = $5::text)
        ORDER BY r.created_at DESC, r.id DESC
        LIMIT $6
        "#,
    )
    .bind(org_id)
    .bind(before_created_at)
    .bind(before_id)
    .bind(filter_workflow_id)
    .bind(filter_status)
    .bind(page_limit)
    .fetch_all(pool)
    .await
}

pub async fn get_run_owner(
    pool: &PgPool,
    run_id: &str,
) -> Result<Option<RunOwnerRow>, sqlx::Error> {
    sqlx::query_as::<_, RunOwnerRow>(
        r#"
        SELECT org_id, status FROM runs WHERE id = $1
        "#,
    )
    .bind(run_id)
    .fetch_optional(pool)
    .await
}

pub async fn get_run_event_seq_for_org(
    pool: &PgPool,
    event_id: &str,
    run_id: &str,
    org_id: &str,
) -> Result<Option<i64>, sqlx::Error> {
    sqlx::query_scalar::<_, i64>(
        r#"
        SELECT seq FROM run_events
        WHERE id = $1 AND run_id = $2 AND org_id = $3
        "#,
    )
    .bind(event_id)
    .bind(run_id)
    .bind(org_id)
    .fetch_optional(pool)
    .await
}

pub async fn list_run_events_after_seq_for_org(
    pool: &PgPool,
    run_id: &str,
    org_id: &str,
    after_seq: i64,
    page_limit: i32,
) -> Result<Vec<RunEventSeqRow>, sqlx::Error> {
    sqlx::query_as::<_, RunEventSeqRow>(
        r#"
        SELECT id, run_id, node_id, type, payload, created_at, seq, actor
        FROM run_events
        WHERE run_id = $1 AND org_id = $2 AND seq > $3::bigint
        ORDER BY seq
        LIMIT $4
        "#,
    )
    .bind(run_id)
    .bind(org_id)
    .bind(after_seq)
    .bind(page_limit)
    .fetch_all(pool)
    .await
}

#[derive(Debug, Clone, FromRow)]
pub struct RunComparisonUsageRow {
    pub run_id: String,
    pub node_id: String,
    pub tokens: i64,
    pub has_cost: bool,
    pub cost_usd: f64,
}

pub async fn list_run_comparison_usage(
    pool: &PgPool,
    org_id: &str,
    run_ids: &[String],
) -> Result<Vec<RunComparisonUsageRow>, sqlx::Error> {
    sqlx::query_as::<_, RunComparisonUsageRow>(
        r#"
        SELECT coalesce(run_id, '')::text AS run_id,
               coalesce(metadata->>'nodeId', '')::text AS node_id,
               coalesce(sum(quantity), 0)::bigint AS tokens,
               count(*) FILTER (WHERE jsonb_typeof(metadata->'costUsd') = 'number') > 0 AS has_cost,
               coalesce(sum((metadata->>'costUsd')::double precision)
                 FILTER (WHERE jsonb_typeof(metadata->'costUsd') = 'number'), 0)::double precision AS cost_usd
        FROM usage_events
        WHERE org_id = $1
          AND metric = 'llm.completion'
          AND run_id = ANY($2::text[])
          AND metadata->>'nodeId' IS NOT NULL
        GROUP BY run_id, metadata->>'nodeId'
        ORDER BY run_id, metadata->>'nodeId'
        "#,
    )
    .bind(org_id)
    .bind(run_ids)
    .fetch_all(pool)
    .await
}
