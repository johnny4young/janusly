use chrono::{DateTime, Utc};
use serde_json::value::RawValue;
use sqlx::types::Json;
use sqlx::{FromRow, PgPool};

#[derive(Debug, Clone, FromRow)]
pub struct RunNodeForExplainRow {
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
pub struct RunEventForExplainRow {
    pub id: String,
    pub run_id: String,
    pub node_id: Option<String>,
    pub event_type: String,
    pub created_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct PatchAuditRow {
    pub created_at: Option<DateTime<Utc>>,
    pub metadata: Option<Json<Box<RawValue>>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct ValidationRunRow {
    pub id: String,
    pub status: String,
    pub validation_evidence_level: Option<String>,
    pub created_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct DeadLetterForEvidenceRow {
    pub id: String,
    pub run_id: String,
    pub node_id: String,
    pub attempt: i32,
    pub status: String,
    pub node_json: Option<Json<Box<RawValue>>>,
    pub error_json: Option<Json<Box<RawValue>>>,
    pub created_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct EvidenceAuditRow {
    pub id: String,
    pub action: String,
    pub target_type: Option<String>,
    pub target_id: Option<String>,
    pub user_id: Option<String>,
    pub metadata: Option<Json<Box<RawValue>>>,
    pub created_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct BriefRecoveryCaseRow {
    pub id: String,
    pub run_id: String,
    pub workflow_id: Option<String>,
    pub detector_id: String,
    pub detector_kind: String,
    pub action: String,
    pub state: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct PendingBriefApprovalRow {
    pub run_id: String,
    pub node_id: String,
    pub workflow_id: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct OpenDeadLetterSummaryRow {
    pub id: String,
    pub run_id: String,
    pub status: String,
    pub created_at: Option<DateTime<Utc>>,
}

pub async fn list_run_nodes_by_run_for_org(
    pool: &PgPool,
    run_id: &str,
    org_id: &str,
) -> Result<Vec<RunNodeForExplainRow>, sqlx::Error> {
    sqlx::query_as::<_, RunNodeForExplainRow>(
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
) -> Result<Vec<RunEventForExplainRow>, sqlx::Error> {
    sqlx::query_as::<_, RunEventForExplainRow>(
        r#"
        SELECT id, run_id, node_id, type AS event_type, created_at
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

pub async fn find_latest_patch_audit_for_run(
    pool: &PgPool,
    org_id: &str,
    run_id: &str,
) -> Result<Option<PatchAuditRow>, sqlx::Error> {
    sqlx::query_as::<_, PatchAuditRow>(
        r#"
        SELECT created_at, metadata
        FROM audit_logs
        WHERE org_id = $1 AND action = 'ai.workflow.patch_suggested'
          AND (metadata ->> 'runId' = $2::text OR target_id = $2::text)
        ORDER BY created_at DESC
        LIMIT 1
        "#,
    )
    .bind(org_id)
    .bind(run_id)
    .fetch_optional(pool)
    .await
}

pub async fn find_latest_validation_run_for_parent(
    pool: &PgPool,
    org_id: &str,
    parent_run_id: &str,
) -> Result<Option<ValidationRunRow>, sqlx::Error> {
    sqlx::query_as::<_, ValidationRunRow>(
        r#"
        SELECT id, status, validation_evidence_level, created_at
        FROM runs
        WHERE org_id = $1 AND parent_run_id = $2 AND replay_mode = 'validation'
        ORDER BY created_at DESC, id DESC
        LIMIT 1
        "#,
    )
    .bind(org_id)
    .bind(parent_run_id)
    .fetch_optional(pool)
    .await
}

pub async fn get_dead_letter_for_evidence(
    pool: &PgPool,
    org_id: &str,
    id: &str,
) -> Result<Option<DeadLetterForEvidenceRow>, sqlx::Error> {
    sqlx::query_as::<_, DeadLetterForEvidenceRow>(
        r#"
        SELECT id, run_id, node_id, attempt, status, node_json, error_json, created_at
        FROM dead_letters
        WHERE id = $1 AND org_id = $2
        "#,
    )
    .bind(id)
    .bind(org_id)
    .fetch_optional(pool)
    .await
}

/// Reads count and rows under one REPEATABLE READ READ ONLY snapshot so
/// auditTrailTotal and auditTrailTruncated cannot diverge concurrently.
pub async fn load_evidence_audit_trail(
    pool: &PgPool,
    org_id: &str,
    target_ids: &[String],
    earliest_rows: i32,
    latest_rows: i32,
) -> Result<(Vec<EvidenceAuditRow>, i32), sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await?;

    let total: i32 = sqlx::query_scalar(
        r#"
        SELECT count(*)::int AS total
        FROM audit_logs
        WHERE org_id = $1 AND target_id = ANY($2::text[])
        "#,
    )
    .bind(org_id)
    .bind(target_ids)
    .fetch_one(&mut *tx)
    .await?;

    let rows = sqlx::query_as::<_, EvidenceAuditRow>(
        r#"
        WITH earliest AS (
          SELECT e.id FROM audit_logs e
          WHERE e.org_id = $1 AND e.target_id = ANY($2::text[])
          ORDER BY e.created_at ASC, e.id ASC LIMIT $3
        ), latest AS (
          SELECT l.id FROM audit_logs l
          WHERE l.org_id = $1 AND l.target_id = ANY($2::text[])
          ORDER BY l.created_at DESC, l.id DESC LIMIT $4
        )
        SELECT a.id, a.action, a.target_type, a.target_id, a.user_id, a.metadata, a.created_at
        FROM audit_logs a
        WHERE a.org_id = $1 AND a.id IN (SELECT id FROM earliest UNION SELECT id FROM latest)
        ORDER BY a.created_at ASC, a.id ASC
        "#,
    )
    .bind(org_id)
    .bind(target_ids)
    .bind(earliest_rows)
    .bind(latest_rows)
    .fetch_all(&mut *tx)
    .await?;

    tx.rollback().await?;
    Ok((rows, total))
}

pub async fn list_operator_brief_recovery_cases(
    pool: &PgPool,
    org_id: &str,
    recurrence_since: DateTime<Utc>,
    page_limit: i32,
) -> Result<Vec<BriefRecoveryCaseRow>, sqlx::Error> {
    sqlx::query_as::<_, BriefRecoveryCaseRow>(
        r#"
        SELECT id, run_id, workflow_id, detector_id, detector_kind, action, state,
               created_at, updated_at
        FROM recovery_cases
        WHERE org_id = $1
          AND source = 'semantic_violation'
          AND (
            state = 'awaiting_approval'
            OR state IN ('detected','contained','diagnosed','candidates_ready','validating')
            OR (state = 'recurred' AND updated_at >= $2)
          )
        ORDER BY
          CASE
            WHEN state = 'awaiting_approval' THEN 1
            WHEN state IN ('detected','contained','diagnosed','candidates_ready','validating') THEN 2
            ELSE 4
          END ASC,
          CASE
            WHEN state IN ('detected','contained','diagnosed','candidates_ready','validating')
              AND action = 'quarantine' THEN 4
            ELSE 3
          END DESC,
          created_at ASC,
          id ASC
        LIMIT $3
        "#,
    )
    .bind(org_id)
    .bind(recurrence_since)
    .bind(page_limit)
    .fetch_all(pool)
    .await
}

pub async fn list_pending_brief_approvals(
    pool: &PgPool,
    org_id: &str,
) -> Result<Vec<PendingBriefApprovalRow>, sqlx::Error> {
    sqlx::query_as::<_, PendingBriefApprovalRow>(
        r#"
        SELECT r.id AS run_id, rn.node_id,
               coalesce(wv.workflow_id, r.workflow_version_id)::text AS workflow_id,
               coalesce(rn.started_at, r.created_at, now()) AS created_at
        FROM runs r
        JOIN run_nodes rn ON rn.run_id = r.id
        LEFT JOIN workflow_versions wv ON wv.id = r.workflow_version_id AND wv.org_id = r.org_id
        WHERE r.org_id = $1 AND r.replay_mode IS NULL
          AND r.status = 'waiting' AND rn.status = 'waiting'
          AND EXISTS (
            SELECT 1
            FROM jsonb_array_elements(coalesce(r.input_json->'workflow'->'nodes', '[]'::jsonb)) AS node
            WHERE node->>'id' = rn.node_id
              AND node->>'type' IN ('approval', 'human_form')
          )
        ORDER BY coalesce(rn.started_at, r.created_at, now()) ASC, r.id ASC, rn.node_id ASC
        LIMIT 20
        "#,
    )
    .bind(org_id)
    .fetch_all(pool)
    .await
}

pub async fn list_open_dead_letter_summaries(
    pool: &PgPool,
    org_id: &str,
    page_limit: i32,
) -> Result<Vec<OpenDeadLetterSummaryRow>, sqlx::Error> {
    sqlx::query_as::<_, OpenDeadLetterSummaryRow>(
        r#"
        SELECT dl.id, dl.run_id, dl.status, dl.created_at
        FROM dead_letters dl
        WHERE dl.org_id = $1
          AND dl.replay_mode IS NULL
          AND dl.status = 'open'
        ORDER BY dl.created_at DESC, dl.id DESC
        LIMIT $2
        "#,
    )
    .bind(org_id)
    .bind(page_limit)
    .fetch_all(pool)
    .await
}
