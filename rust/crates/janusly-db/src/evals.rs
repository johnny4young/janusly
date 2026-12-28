use chrono::{DateTime, Utc};
use serde_json::value::RawValue;
use sqlx::types::Json;
use sqlx::{FromRow, PgPool, Postgres, Transaction};

#[derive(Debug, Clone, FromRow)]
pub struct EvalDatasetRow {
    pub id: String,
    pub org_id: String,
    pub name: String,
    pub description: String,
    pub workflow_id: Option<String>,
    pub example_count: i32,
    pub retention_days: Option<i32>,
    pub created_by: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct EvalExampleRow {
    pub id: String,
    pub org_id: String,
    pub dataset_id: String,
    pub source_feedback_id: String,
    pub workflow_id: Option<String>,
    pub dead_letter_id: Option<String>,
    pub failure_signature: String,
    pub input_context: String,
    pub expected_approach_label: String,
    pub accepted: bool,
    pub suggestion_mode: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct EligibleFeedbackForEvalRow {
    pub feedback_id: String,
    pub workflow_id: String,
    pub dead_letter_id: String,
    pub approach_label: String,
    pub suggestion_mode: String,
    pub comment: Option<String>,
    pub accepted_at: DateTime<Utc>,
    pub failure_signature: Option<String>,
}

#[derive(Debug, Clone, FromRow)]
pub struct ExperimentRow {
    pub id: String,
    pub org_id: String,
    pub name: String,
    pub kind: String,
    pub control_ref: String,
    pub candidate_ref: String,
    pub eval_dataset_id: String,
    pub scorer_kind: String,
    pub status: String,
    pub summary_json: Option<Json<Box<RawValue>>>,
    pub created_by: Option<String>,
    pub created_at: DateTime<Utc>,
    pub completed_at: Option<DateTime<Utc>>,
}

pub struct NewEvalDataset<'a> {
    pub id: &'a str,
    pub org_id: &'a str,
    pub name: &'a str,
    pub description: &'a str,
    pub workflow_id: Option<&'a str>,
    pub example_count: i32,
    pub retention_days: Option<i32>,
    pub created_by: Option<&'a str>,
}

pub struct NewEvalExample {
    pub id: String,
    pub org_id: String,
    pub dataset_id: String,
    pub source_feedback_id: String,
    pub workflow_id: Option<String>,
    pub dead_letter_id: Option<String>,
    pub failure_signature: String,
    pub input_context: String,
    pub expected_approach_label: String,
    pub accepted: bool,
    pub suggestion_mode: String,
    pub created_at: DateTime<Utc>,
}

pub async fn list_eval_datasets(
    pool: &PgPool,
    org_id: &str,
) -> Result<Vec<EvalDatasetRow>, sqlx::Error> {
    sqlx::query_as::<_, EvalDatasetRow>(
        r#"
        SELECT id, org_id, name, description, workflow_id, example_count,
               retention_days, created_by, created_at
        FROM eval_datasets
        WHERE org_id = $1
        ORDER BY created_at DESC
        LIMIT 100
        "#,
    )
    .bind(org_id)
    .fetch_all(pool)
    .await
}

pub async fn get_eval_dataset(
    pool: &PgPool,
    org_id: &str,
    id: &str,
) -> Result<Option<EvalDatasetRow>, sqlx::Error> {
    sqlx::query_as::<_, EvalDatasetRow>(
        r#"
        SELECT id, org_id, name, description, workflow_id, example_count,
               retention_days, created_by, created_at
        FROM eval_datasets
        WHERE org_id = $1 AND id = $2
        "#,
    )
    .bind(org_id)
    .bind(id)
    .fetch_optional(pool)
    .await
}

pub async fn get_eval_dataset_tx(
    tx: &mut Transaction<'_, Postgres>,
    org_id: &str,
    id: &str,
) -> Result<Option<EvalDatasetRow>, sqlx::Error> {
    sqlx::query_as::<_, EvalDatasetRow>(
        r#"
        SELECT id, org_id, name, description, workflow_id, example_count,
               retention_days, created_by, created_at
        FROM eval_datasets
        WHERE org_id = $1 AND id = $2
        "#,
    )
    .bind(org_id)
    .bind(id)
    .fetch_optional(&mut **tx)
    .await
}

pub async fn find_eval_dataset_by_name(
    pool: &PgPool,
    org_id: &str,
    name: &str,
) -> Result<Option<EvalDatasetRow>, sqlx::Error> {
    sqlx::query_as::<_, EvalDatasetRow>(
        r#"
        SELECT id, org_id, name, description, workflow_id, example_count,
               retention_days, created_by, created_at
        FROM eval_datasets
        WHERE org_id = $1 AND name = $2
        "#,
    )
    .bind(org_id)
    .bind(name)
    .fetch_optional(pool)
    .await
}

pub async fn query_eligible_feedback_for_eval(
    pool: &PgPool,
    org_id: &str,
    workflow_id: Option<&str>,
) -> Result<Vec<EligibleFeedbackForEvalRow>, sqlx::Error> {
    sqlx::query_as::<_, EligibleFeedbackForEvalRow>(
        r#"
        SELECT rf.id AS feedback_id, rf.workflow_id, rf.dead_letter_id,
               rf.approach_label, rf.suggestion_mode, rf.comment,
               COALESCE(rf.created_at, now())::timestamptz AS accepted_at,
               rf.failure_signature
        FROM recovery_feedback rf
        WHERE rf.org_id = $1
          AND rf.accepted = true AND rf.eval_consent = true
          AND ($2::text IS NULL OR rf.workflow_id = $2::text)
        ORDER BY accepted_at DESC, rf.id DESC
        LIMIT 500
        "#,
    )
    .bind(org_id)
    .bind(workflow_id)
    .fetch_all(pool)
    .await
}

pub async fn insert_eval_dataset_tx(
    tx: &mut Transaction<'_, Postgres>,
    params: &NewEvalDataset<'_>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
        INSERT INTO eval_datasets (id, org_id, name, description, workflow_id,
                                   example_count, retention_days, created_by)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
        "#,
    )
    .bind(params.id)
    .bind(params.org_id)
    .bind(params.name)
    .bind(params.description)
    .bind(params.workflow_id)
    .bind(params.example_count)
    .bind(params.retention_days)
    .bind(params.created_by)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub async fn insert_eval_example_tx(
    tx: &mut Transaction<'_, Postgres>,
    example: &NewEvalExample,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
        INSERT INTO eval_examples (id, org_id, dataset_id, source_feedback_id, workflow_id,
                                   dead_letter_id, failure_signature, input_context,
                                   expected_approach_label, accepted, suggestion_mode, created_at)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)
        "#,
    )
    .bind(&example.id)
    .bind(&example.org_id)
    .bind(&example.dataset_id)
    .bind(&example.source_feedback_id)
    .bind(&example.workflow_id)
    .bind(&example.dead_letter_id)
    .bind(&example.failure_signature)
    .bind(&example.input_context)
    .bind(&example.expected_approach_label)
    .bind(example.accepted)
    .bind(&example.suggestion_mode)
    .bind(example.created_at)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub async fn list_eval_examples(
    pool: &PgPool,
    org_id: &str,
    dataset_id: &str,
) -> Result<Vec<EvalExampleRow>, sqlx::Error> {
    sqlx::query_as::<_, EvalExampleRow>(
        r#"
        SELECT id, org_id, dataset_id, source_feedback_id, workflow_id, dead_letter_id,
               failure_signature, input_context, expected_approach_label, accepted,
               suggestion_mode, created_at
        FROM eval_examples
        WHERE org_id = $1 AND dataset_id = $2
        ORDER BY created_at DESC, id DESC
        LIMIT 500
        "#,
    )
    .bind(org_id)
    .bind(dataset_id)
    .fetch_all(pool)
    .await
}

pub async fn delete_eval_examples_for_dataset_tx(
    tx: &mut Transaction<'_, Postgres>,
    org_id: &str,
    dataset_id: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM eval_examples WHERE org_id = $1 AND dataset_id = $2")
        .bind(org_id)
        .bind(dataset_id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

pub async fn delete_eval_dataset_tx(
    tx: &mut Transaction<'_, Postgres>,
    org_id: &str,
    id: &str,
) -> Result<u64, sqlx::Error> {
    let result = sqlx::query("DELETE FROM eval_datasets WHERE org_id = $1 AND id = $2")
        .bind(org_id)
        .bind(id)
        .execute(&mut **tx)
        .await?;
    Ok(result.rows_affected())
}

pub async fn list_experiments(
    pool: &PgPool,
    org_id: &str,
) -> Result<Vec<ExperimentRow>, sqlx::Error> {
    sqlx::query_as::<_, ExperimentRow>(
        r#"
        SELECT id, org_id, name, kind, control_ref, candidate_ref, eval_dataset_id,
               scorer_kind, status, summary_json, created_by, created_at, completed_at
        FROM experiments
        WHERE org_id = $1
        ORDER BY created_at DESC
        LIMIT 100
        "#,
    )
    .bind(org_id)
    .fetch_all(pool)
    .await
}

pub async fn get_experiment(
    pool: &PgPool,
    org_id: &str,
    id: &str,
) -> Result<Option<ExperimentRow>, sqlx::Error> {
    sqlx::query_as::<_, ExperimentRow>(
        r#"
        SELECT id, org_id, name, kind, control_ref, candidate_ref, eval_dataset_id,
               scorer_kind, status, summary_json, created_by, created_at, completed_at
        FROM experiments
        WHERE org_id = $1 AND id = $2
        "#,
    )
    .bind(org_id)
    .bind(id)
    .fetch_optional(pool)
    .await
}
