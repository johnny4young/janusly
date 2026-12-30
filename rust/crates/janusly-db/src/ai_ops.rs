use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::types::Json;
use sqlx::{FromRow, PgPool};

use crate::prompts::{
    PromptRow, PromptVersionRow, get_prompt_by_name, get_prompt_version_by_id,
    get_prompt_version_by_number,
};

/* ----------------------------- Usage Events ------------------------------- */

pub struct NewUsageEvent<'a> {
    pub id: &'a str,
    pub org_id: &'a str,
    pub user_id: Option<&'a str>,
    pub run_id: Option<&'a str>,
    pub metric: &'a str,
    pub quantity: i32,
    pub metadata: &'a Value,
}

pub async fn insert_usage_event(
    pool: &PgPool,
    params: NewUsageEvent<'_>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
        INSERT INTO usage_events (id, org_id, user_id, run_id, metric, quantity, metadata)
        VALUES ($1, $2, $3, $4, $5, $6, $7)
        "#,
    )
    .bind(params.id)
    .bind(params.org_id)
    .bind(params.user_id)
    .bind(params.run_id)
    .bind(params.metric)
    .bind(params.quantity)
    .bind(Json(params.metadata))
    .execute(pool)
    .await?;
    Ok(())
}

/* ----------------------------- AI Budget ---------------------------------- */

pub async fn sum_org_llm_spend_this_month(
    pool: &PgPool,
    org_id: &str,
) -> Result<Option<f64>, sqlx::Error> {
    sqlx::query_scalar::<_, Option<f64>>(
        r#"
        SELECT sum((metadata->>'costUsd')::double precision)
        FROM usage_events
        WHERE org_id = $1 AND metric = 'llm.completion'
          AND created_at >= date_trunc('month', now())
          AND jsonb_typeof(metadata->'costUsd') = 'number'
        "#,
    )
    .bind(org_id)
    .fetch_one(pool)
    .await
}

pub async fn sum_workflow_llm_spend_this_month(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
) -> Result<Option<f64>, sqlx::Error> {
    sqlx::query_scalar::<_, Option<f64>>(
        r#"
        SELECT sum((metadata->>'costUsd')::double precision)::double precision
        FROM usage_events
        WHERE org_id = $1 AND metric = 'llm.completion'
          AND metadata->>'workflowId' = $2::text
          AND created_at >= date_trunc('month', now())
          AND jsonb_typeof(metadata->'costUsd') = 'number'
        "#,
    )
    .bind(org_id)
    .bind(workflow_id)
    .fetch_one(pool)
    .await
}

pub async fn count_recent_budget_warnings(
    pool: &PgPool,
    org_id: &str,
    since: DateTime<Utc>,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar::<_, i64>(
        r#"
        SELECT count(*) FROM audit_logs
        WHERE org_id = $1 AND action = 'billing.budget.warned' AND created_at >= $2
        "#,
    )
    .bind(org_id)
    .bind(since)
    .fetch_one(pool)
    .await
}

/* ----------------------------- Memory Entries ----------------------------- */

pub struct NewMemoryEntry<'a> {
    pub id: &'a str,
    pub org_id: &'a str,
    pub workflow_id: &'a str,
    pub run_id: &'a str,
    pub kind: &'a str,
    pub content: &'a str,
    pub embedding_literal: &'a str,
    pub embedding_provider: &'a str,
    pub embedding_model: &'a str,
    pub embedding_dimension: i32,
    pub metadata_json: &'a Value,
    pub retention_days: i32,
}

pub async fn insert_memory_entry(
    pool: &PgPool,
    params: NewMemoryEntry<'_>,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        r#"
        INSERT INTO memory_entries
            (id, org_id, workflow_id, run_id, kind, content, embedding, embedding_provider,
             embedding_model, embedding_dimension, metadata, retain_until)
        VALUES ($1, $2, NULLIF($3,''), NULLIF($4,''), $5, $6, $7::vector, $8, $9, $10, $11,
                now() + ($12 || ' days')::interval)
        ON CONFLICT (org_id, run_id, kind)
        WHERE kind = 'run_summary' AND run_id IS NOT NULL
        DO NOTHING
        "#,
    )
    .bind(params.id)
    .bind(params.org_id)
    .bind(params.workflow_id)
    .bind(params.run_id)
    .bind(params.kind)
    .bind(params.content)
    .bind(params.embedding_literal)
    .bind(params.embedding_provider)
    .bind(params.embedding_model)
    .bind(params.embedding_dimension)
    .bind(Json(params.metadata_json))
    .bind(params.retention_days.to_string())
    .execute(pool)
    .await?;
    Ok(res.rows_affected())
}

#[derive(Debug, Clone, FromRow)]
pub struct MemoryRecallRow {
    pub id: String,
    pub kind: String,
    pub content: String,
    pub workflow_id: String,
    pub run_id: String,
    pub similarity: f64,
    pub metadata: Json<Value>,
}

pub async fn recall_memory_entries(
    pool: &PgPool,
    org_id: &str,
    kind: &str,
    embedding_literal: &str,
    prefer_workflow: bool,
    workflow_id: &str,
    max_entries: i64,
) -> Result<Vec<MemoryRecallRow>, sqlx::Error> {
    sqlx::query_as::<_, MemoryRecallRow>(
        r#"
        SELECT id, kind, content, COALESCE(workflow_id, '') AS workflow_id,
               COALESCE(run_id, '') AS run_id,
               1 - (embedding <=> $3::vector) AS similarity, metadata
        FROM memory_entries
        WHERE org_id = $1 AND kind = $2 AND retain_until > now()
          AND (hold_until IS NULL OR hold_until <= now())
        ORDER BY CASE WHEN $4::boolean AND workflow_id = NULLIF($5::text, '') THEN 0 ELSE 1 END,
                 embedding <=> $3::vector, id
        LIMIT $6
        "#,
    )
    .bind(org_id)
    .bind(kind)
    .bind(embedding_literal)
    .bind(prefer_workflow)
    .bind(workflow_id)
    .bind(max_entries)
    .fetch_all(pool)
    .await
}

/* --------------------------- Recovery Feedback ---------------------------- */

pub struct RecordFeedbackParams<'a> {
    pub id: &'a str,
    pub health_id: &'a str,
    pub org_id: &'a str,
    pub user_id: Option<&'a str>,
    pub dead_letter_id: &'a str,
    pub workflow_id: &'a str,
    pub suggestion_mode: &'a str,
    pub approach_label: &'a str,
    pub accepted: bool,
    pub raw_confidence: Option<i32>,
    pub comment: Option<&'a str>,
    pub eval_consent: bool,
    pub failure_signature: Option<&'a str>,
}

pub async fn record_recovery_feedback(
    pool: &PgPool,
    p: RecordFeedbackParams<'_>,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar::<_, bool>(
        r#"
        WITH recorded AS (
          INSERT INTO recovery_feedback (id, org_id, user_id, dead_letter_id, workflow_id,
            suggestion_mode, approach_label, accepted, raw_confidence, comment, eval_consent,
            failure_signature)
          VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)
          ON CONFLICT (id) DO UPDATE SET
            created_at = EXCLUDED.created_at, failure_signature = EXCLUDED.failure_signature
          RETURNING org_id, workflow_id, approach_label, accepted, created_at, (xmax = 0) AS inserted
        )
        INSERT INTO recovery_feedback_health (id, org_id, workflow_id, approach_label,
          feedback_last_seen, accepted_fix_last_seen)
        SELECT $13, org_id, workflow_id, approach_label, created_at,
               CASE WHEN accepted THEN created_at ELSE NULL END
        FROM recorded
        ON CONFLICT (org_id, workflow_id, approach_label) DO UPDATE SET
          feedback_last_seen = GREATEST(
            EXCLUDED.feedback_last_seen,
            recovery_feedback_health.feedback_last_seen
          ),
          accepted_fix_last_seen = CASE
            WHEN EXCLUDED.accepted_fix_last_seen IS NULL
              THEN recovery_feedback_health.accepted_fix_last_seen
            ELSE COALESCE(
              GREATEST(
                EXCLUDED.accepted_fix_last_seen,
                recovery_feedback_health.accepted_fix_last_seen
              ),
              EXCLUDED.accepted_fix_last_seen
            )
          END
        RETURNING (SELECT inserted FROM recorded)::boolean AS inserted
        "#,
    )
    .bind(p.id)
    .bind(p.org_id)
    .bind(p.user_id)
    .bind(p.dead_letter_id)
    .bind(p.workflow_id)
    .bind(p.suggestion_mode)
    .bind(p.approach_label)
    .bind(p.accepted)
    .bind(p.raw_confidence)
    .bind(p.comment)
    .bind(p.eval_consent)
    .bind(p.failure_signature)
    .bind(p.health_id)
    .fetch_one(pool)
    .await
}

/* ----------------------------- Experiments -------------------------------- */

pub struct NewExperiment<'a> {
    pub id: &'a str,
    pub org_id: &'a str,
    pub name: &'a str,
    pub kind: &'a str,
    pub control_ref: &'a str,
    pub candidate_ref: &'a str,
    pub eval_dataset_id: &'a str,
    pub scorer_kind: &'a str,
    pub created_by: Option<&'a str>,
}

pub async fn insert_experiment(pool: &PgPool, p: NewExperiment<'_>) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
        INSERT INTO experiments (id, org_id, name, kind, control_ref, candidate_ref,
                                 eval_dataset_id, scorer_kind, status, created_by)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 'running', $9)
        "#,
    )
    .bind(p.id)
    .bind(p.org_id)
    .bind(p.name)
    .bind(p.kind)
    .bind(p.control_ref)
    .bind(p.candidate_ref)
    .bind(p.eval_dataset_id)
    .bind(p.scorer_kind)
    .bind(p.created_by)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn complete_experiment(
    pool: &PgPool,
    org_id: &str,
    id: &str,
    status: &str,
    summary_json: &Value,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        r#"
        UPDATE experiments
        SET status = $3, summary_json = $4, completed_at = now()
        WHERE org_id = $1 AND id = $2 AND status = 'running'
        "#,
    )
    .bind(org_id)
    .bind(id)
    .bind(status)
    .bind(Json(summary_json))
    .execute(pool)
    .await?;
    Ok(res.rows_affected())
}

/* ----------------------------- Prompts Resolution ------------------------- */

pub async fn get_prompt_row_by_id(
    pool: &PgPool,
    org_id: &str,
    id: &str,
) -> Result<Option<PromptRow>, sqlx::Error> {
    sqlx::query_as::<_, PromptRow>(
        "SELECT id, org_id, name, description, pinned_version_id, created_by, created_at, updated_at \
         FROM prompts WHERE org_id = $1 AND id = $2",
    )
    .bind(org_id)
    .bind(id)
    .fetch_optional(pool)
    .await
}

pub async fn get_latest_published_prompt_version(
    pool: &PgPool,
    org_id: &str,
    prompt_id: &str,
) -> Result<Option<PromptVersionRow>, sqlx::Error> {
    sqlx::query_as::<_, PromptVersionRow>(
        "SELECT id, org_id, prompt_id, version, template_text, variables, status, created_by, created_at \
         FROM prompt_versions WHERE org_id = $1 AND prompt_id = $2 AND status = 'published' \
         ORDER BY version DESC LIMIT 1",
    )
    .bind(org_id)
    .bind(prompt_id)
    .fetch_optional(pool)
    .await
}

pub async fn resolve_active_prompt_version(
    pool: &PgPool,
    org_id: &str,
    prompt_id: &str,
) -> Result<Option<PromptVersionRow>, sqlx::Error> {
    let Some(prompt) = get_prompt_row_by_id(pool, org_id, prompt_id).await? else {
        return Ok(None);
    };
    if let Some(ref pinned_id) = prompt.pinned_version_id
        && let Some(pinned) = get_prompt_version_by_id(pool, org_id, pinned_id).await?
    {
        return Ok(Some(pinned));
    }
    get_latest_published_prompt_version(pool, org_id, prompt_id).await
}

pub async fn resolve_prompt_version_by_name(
    pool: &PgPool,
    org_id: &str,
    name: &str,
    version: i32,
) -> Result<Option<(PromptRow, PromptVersionRow)>, sqlx::Error> {
    let Some(prompt) = get_prompt_by_name(pool, org_id, name).await? else {
        return Ok(None);
    };
    let active = if version > 0 {
        get_prompt_version_by_number(pool, org_id, &prompt.id, version).await?
    } else {
        resolve_active_prompt_version(pool, org_id, &prompt.id).await?
    };
    Ok(active.map(|v| (prompt, v)))
}
