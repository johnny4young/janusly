use chrono::{DateTime, Utc};
use serde_json::value::RawValue;
use serde_json::Value;
use sqlx::types::Json;
use sqlx::{FromRow, PgPool};

/* ----------------------------- snippets ----------------------------- */

#[derive(Debug, Clone, FromRow)]
pub struct SnippetRow {
    pub id: String,
    pub org_id: String,
    pub name: String,
    pub description: String,
    pub category: String,
    pub tags: Json<Box<RawValue>>,
    pub builtin: bool,
    pub nodes_json: Json<Box<RawValue>>,
    pub edges_json: Json<Box<RawValue>>,
    pub entry_node_id: Option<String>,
    pub created_by: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

pub async fn list_snippets(pool: &PgPool, org_id: &str) -> Result<Vec<SnippetRow>, sqlx::Error> {
    sqlx::query_as::<_, SnippetRow>(
        r#"
        SELECT id, org_id, name, description, category, tags, builtin,
               nodes_json, edges_json, entry_node_id, created_by, created_at, updated_at
        FROM snippets
        WHERE org_id = $1
        ORDER BY lower(name)
        LIMIT 200
        "#,
    )
    .bind(org_id)
    .fetch_all(pool)
    .await
}

pub async fn get_snippet(
    pool: &PgPool,
    org_id: &str,
    id: &str,
) -> Result<Option<SnippetRow>, sqlx::Error> {
    sqlx::query_as::<_, SnippetRow>(
        r#"
        SELECT id, org_id, name, description, category, tags, builtin,
               nodes_json, edges_json, entry_node_id, created_by, created_at, updated_at
        FROM snippets
        WHERE org_id = $1 AND id = $2
        "#,
    )
    .bind(org_id)
    .bind(id)
    .fetch_optional(pool)
    .await
}

pub async fn delete_snippet(
    pool: &PgPool,
    org_id: &str,
    id: &str,
) -> Result<Option<SnippetRow>, sqlx::Error> {
    sqlx::query_as::<_, SnippetRow>(
        r#"
        DELETE FROM snippets
        WHERE org_id = $1 AND id = $2 AND builtin = false
        RETURNING id, org_id, name, description, category, tags, builtin,
                  nodes_json, edges_json, entry_node_id, created_by, created_at, updated_at
        "#,
    )
    .bind(org_id)
    .bind(id)
    .fetch_optional(pool)
    .await
}

pub async fn find_snippet_by_name(
    pool: &PgPool,
    org_id: &str,
    name: &str,
) -> Result<Option<SnippetRow>, sqlx::Error> {
    sqlx::query_as::<_, SnippetRow>(
        r#"
        SELECT id, org_id, name, description, category, tags, builtin,
               nodes_json, edges_json, entry_node_id, created_by, created_at, updated_at
        FROM snippets
        WHERE org_id = $1 AND lower(name) = lower($2)
        "#,
    )
    .bind(org_id)
    .bind(name)
    .fetch_optional(pool)
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn insert_snippet(
    pool: &PgPool,
    id: &str,
    org_id: &str,
    name: &str,
    description: &str,
    category: &str,
    tags_json: &str,
    nodes_json: &str,
    edges_json: &str,
    entry_node_id: Option<&str>,
    created_by: Option<&str>,
) -> Result<SnippetRow, sqlx::Error> {
    sqlx::query_as::<_, SnippetRow>(
        r#"
        INSERT INTO snippets (id, org_id, name, description, category, tags, builtin,
                              nodes_json, edges_json, entry_node_id, created_by)
        VALUES ($1, $2, $3, $4, $5, $6::jsonb, false, $7::jsonb, $8::jsonb, $9, $10)
        RETURNING id, org_id, name, description, category, tags, builtin,
                  nodes_json, edges_json, entry_node_id, created_by, created_at, updated_at
        "#,
    )
    .bind(id)
    .bind(org_id)
    .bind(name)
    .bind(description)
    .bind(category)
    .bind(tags_json)
    .bind(nodes_json)
    .bind(edges_json)
    .bind(entry_node_id)
    .bind(created_by)
    .fetch_one(pool)
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn update_snippet(
    pool: &PgPool,
    org_id: &str,
    id: &str,
    name: &str,
    description: &str,
    category: &str,
    tags_json: &str,
    nodes_json: &str,
    edges_json: &str,
    entry_node_id: Option<&str>,
) -> Result<Option<SnippetRow>, sqlx::Error> {
    sqlx::query_as::<_, SnippetRow>(
        r#"
        UPDATE snippets
        SET name = $3, description = $4, category = $5, tags = $6::jsonb,
            nodes_json = $7::jsonb, edges_json = $8::jsonb, entry_node_id = $9, updated_at = now()
        WHERE org_id = $1 AND id = $2 AND builtin = false
        RETURNING id, org_id, name, description, category, tags, builtin,
                  nodes_json, edges_json, entry_node_id, created_by, created_at, updated_at
        "#,
    )
    .bind(org_id)
    .bind(id)
    .bind(name)
    .bind(description)
    .bind(category)
    .bind(tags_json)
    .bind(nodes_json)
    .bind(edges_json)
    .bind(entry_node_id)
    .fetch_optional(pool)
    .await
}

/* ----------------------------- onboarding ----------------------------- */

#[derive(Debug, Clone, FromRow)]
pub struct OnboardingProgressRow {
    pub id: String,
    pub org_id: String,
    pub user_id: String,
    pub step: String,
    pub status: String,
    pub skipped_at: Option<DateTime<Utc>>,
    pub completed_at: Option<DateTime<Utc>>,
    pub restarted_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct OnboardingSignalsRow {
    pub credential_configured: bool,
    pub pack_installed: bool,
    pub first_run_succeeded: bool,
    pub failure_injected: bool,
    pub recovery_applied: Option<bool>,
}

pub async fn ensure_onboarding_row(
    pool: &PgPool,
    id: &str,
    org_id: &str,
    user_id: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
        INSERT INTO onboarding_progress (id, org_id, user_id, step, status)
        VALUES ($1, $2, $3, 'org_created', 'active')
        ON CONFLICT (org_id, user_id) DO NOTHING
        "#,
    )
    .bind(id)
    .bind(org_id)
    .bind(user_id)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn get_onboarding_progress(
    pool: &PgPool,
    org_id: &str,
    user_id: &str,
) -> Result<Option<OnboardingProgressRow>, sqlx::Error> {
    sqlx::query_as::<_, OnboardingProgressRow>(
        r#"
        SELECT id, org_id, user_id, step, status, skipped_at, completed_at, restarted_at
        FROM onboarding_progress
        WHERE org_id = $1 AND user_id = $2
        "#,
    )
    .bind(org_id)
    .bind(user_id)
    .fetch_optional(pool)
    .await
}

pub async fn resolve_onboarding_signals(
    pool: &PgPool,
    org_id: &str,
    since: Option<DateTime<Utc>>,
) -> Result<OnboardingSignalsRow, sqlx::Error> {
    sqlx::query_as::<_, OnboardingSignalsRow>(
        r#"
        SELECT
          EXISTS(SELECT 1 FROM credentials c WHERE c.org_id = $1
                 AND ($2::timestamptz IS NULL OR c.created_at >= $2::timestamptz)) AS credential_configured,
          EXISTS(SELECT 1 FROM audit_logs a WHERE a.org_id = $1 AND a.action = 'workflow.pack_imported'
                 AND ($2::timestamptz IS NULL OR a.created_at >= $2::timestamptz)) AS pack_installed,
          EXISTS(SELECT 1 FROM runs r WHERE r.org_id = $1 AND r.status = 'succeeded'
                 AND ($2::timestamptz IS NULL OR r.created_at >= $2::timestamptz)) AS first_run_succeeded,
          EXISTS(SELECT 1 FROM dead_letters d WHERE d.org_id = $1
                 AND ($2::timestamptz IS NULL OR d.created_at >= $2::timestamptz)) AS failure_injected,
          (EXISTS(SELECT 1 FROM dead_letters d2 WHERE d2.org_id = $1 AND d2.status IN ('replayed','resolved')
                  AND ($2::timestamptz IS NULL OR d2.created_at >= $2::timestamptz))
           OR EXISTS(SELECT 1 FROM recovery_items ri WHERE ri.org_id = $1 AND ri.status = 'resolved'
                  AND ($2::timestamptz IS NULL OR ri.created_at >= $2::timestamptz))) AS recovery_applied
        "#,
    )
    .bind(org_id)
    .bind(since)
    .fetch_one(pool)
    .await
}

pub async fn set_onboarding_step(
    pool: &PgPool,
    org_id: &str,
    user_id: &str,
    step: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE onboarding_progress SET step = $3, updated_at = now() WHERE org_id = $1 AND user_id = $2",
    )
    .bind(org_id)
    .bind(user_id)
    .bind(step)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn complete_onboarding_cas(
    pool: &PgPool,
    org_id: &str,
    user_id: &str,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        r#"
        UPDATE onboarding_progress
        SET status = 'completed', step = 'completed', completed_at = now(), updated_at = now()
        WHERE org_id = $1 AND user_id = $2 AND status != 'completed'
        "#,
    )
    .bind(org_id)
    .bind(user_id)
    .execute(pool)
    .await?;
    Ok(res.rows_affected())
}

pub async fn set_onboarding_status(
    pool: &PgPool,
    org_id: &str,
    user_id: &str,
    status: &str,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        r#"
        UPDATE onboarding_progress
        SET status = $3,
            skipped_at = CASE WHEN $3::text = 'skipped' THEN now() ELSE NULL END,
            updated_at = now()
        WHERE org_id = $1 AND user_id = $2 AND status != 'completed' AND status != $3::text
        "#,
    )
    .bind(org_id)
    .bind(user_id)
    .bind(status)
    .execute(pool)
    .await?;
    Ok(res.rows_affected())
}

pub async fn restart_onboarding(
    pool: &PgPool,
    org_id: &str,
    user_id: &str,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        r#"
        UPDATE onboarding_progress
        SET status = 'active', step = 'org_created', skipped_at = NULL,
            completed_at = NULL, restarted_at = now(), updated_at = now()
        WHERE org_id = $1 AND user_id = $2
        "#,
    )
    .bind(org_id)
    .bind(user_id)
    .execute(pool)
    .await?;
    Ok(res.rows_affected())
}

/* -------------------------- DLQ entry detail -------------------------- */

#[derive(Debug, Clone, FromRow)]
pub struct DeadLetterDetailRow {
    pub id: String,
    pub org_id: String,
    pub run_id: String,
    pub node_id: String,
    pub attempt: i32,
    pub workflow_json: Option<Json<Box<RawValue>>>,
    pub node_json: Option<Json<Box<RawValue>>>,
    pub error_json: Option<Json<Box<RawValue>>>,
    pub status: String,
    pub replayed_at: Option<DateTime<Utc>>,
    pub created_at: Option<DateTime<Utc>>,
    pub replay_claimed_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct RunLoopItemSummaryRow {
    pub total_count: i32,
    pub succeeded_count: i32,
    pub failed_count: i32,
    pub unknown_count: i32,
    pub in_flight_count: i32,
    pub tool: String,
    pub has_loop_state: bool,
}

pub async fn get_dead_letter_detail(
    pool: &PgPool,
    org_id: &str,
    id: &str,
) -> Result<Option<DeadLetterDetailRow>, sqlx::Error> {
    sqlx::query_as::<_, DeadLetterDetailRow>(
        r#"
        SELECT id, org_id, run_id, node_id, attempt, workflow_json, node_json,
               error_json, status, replayed_at, created_at, replay_claimed_at
        FROM dead_letters
        WHERE id = $1 AND org_id = $2
        "#,
    )
    .bind(id)
    .bind(org_id)
    .fetch_optional(pool)
    .await
}

pub async fn get_run_loop_item_summary(
    pool: &PgPool,
    org_id: &str,
    run_id: &str,
    node_id: &str,
) -> Result<Option<RunLoopItemSummaryRow>, sqlx::Error> {
    sqlx::query_as::<_, RunLoopItemSummaryRow>(
        r#"
        SELECT
          COALESCE(rn.loop_item_count, 0)::int AS total_count,
          COUNT(*) FILTER (WHERE rli.status = 'succeeded')::int AS succeeded_count,
          COUNT(*) FILTER (WHERE rli.status = 'failed')::int AS failed_count,
          COUNT(*) FILTER (
            WHERE rli.status = 'unknown'
               OR (rli.status = 'in_flight' AND rn.status = 'failed')
          )::int AS unknown_count,
          COUNT(*) FILTER (WHERE rli.status = 'in_flight' AND rn.status <> 'failed')::int AS in_flight_count,
          COALESCE(MAX(rli.tool), '')::text AS tool,
          (rn.loop_item_count IS NOT NULL)::boolean AS has_loop_state
        FROM run_nodes rn
        LEFT JOIN run_loop_items rli
          ON rli.org_id = rn.org_id
         AND rli.run_id = rn.run_id
         AND rli.node_id = rn.node_id
        WHERE rn.org_id = $1 AND rn.run_id = $2 AND rn.node_id = $3
        GROUP BY rn.id
        "#,
    )
    .bind(org_id)
    .bind(run_id)
    .bind(node_id)
    .fetch_optional(pool)
    .await
}

/* --------------------------- external runtimes --------------------------- */

#[derive(Debug, Clone, FromRow)]
pub struct ExternalRuntimeConnectionRow {
    pub id: String,
    pub org_id: String,
    pub name: String,
    pub runtime_key: String,
    pub signing_credential_name: String,
    pub enabled: bool,
    pub created_by: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct ExternalWorkflowRow {
    pub id: String,
    pub org_id: String,
    pub connection_id: String,
    pub external_workflow_id: String,
    pub name: String,
    pub version: Option<String>,
    pub snapshot_json: Option<Json<Box<RawValue>>>,
    pub evidence_json: Option<Json<Box<RawValue>>>,
    pub last_sequence: i64,
    pub last_event_id: Option<String>,
    pub last_observed_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct ExternalRunRow {
    pub id: String,
    pub org_id: String,
    pub connection_id: String,
    pub external_workflow_id: String,
    pub external_run_id: String,
    pub status: String,
    pub started_at: Option<DateTime<Utc>>,
    pub completed_at: Option<DateTime<Utc>>,
    pub snapshot_json: Option<Json<Box<RawValue>>>,
    pub evidence_json: Option<Json<Box<RawValue>>>,
    pub last_sequence: i64,
    pub last_event_id: Option<String>,
    pub last_observed_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct ExternalRunStepRow {
    pub id: String,
    pub org_id: String,
    pub connection_id: String,
    pub external_workflow_id: String,
    pub external_run_id: String,
    pub external_step_id: String,
    pub name: String,
    pub status: String,
    pub attempt: i32,
    pub started_at: Option<DateTime<Utc>>,
    pub completed_at: Option<DateTime<Utc>>,
    pub snapshot_json: Option<Json<Box<RawValue>>>,
    pub evidence_json: Option<Json<Box<RawValue>>>,
    pub last_sequence: i64,
    pub last_event_id: Option<String>,
    pub last_observed_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct ExternalRecoveryCaseRow {
    pub id: String,
    pub org_id: String,
    pub connection_id: String,
    pub subject_key: String,
    pub subject_kind: String,
    pub external_workflow_id: String,
    pub external_run_id: String,
    pub external_step_id: Option<String>,
    pub state: String,
    pub failure_snapshot_json: Option<Json<Box<RawValue>>>,
    pub evidence_json: Option<Json<Box<RawValue>>>,
    pub first_detected_at: DateTime<Utc>,
    pub last_observed_at: DateTime<Utc>,
    pub observed_recovered_at: Option<DateTime<Utc>>,
    pub last_sequence: i64,
    pub last_event_id: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

pub async fn list_external_runtime_connections(
    pool: &PgPool,
    org_id: &str,
) -> Result<Vec<ExternalRuntimeConnectionRow>, sqlx::Error> {
    sqlx::query_as::<_, ExternalRuntimeConnectionRow>(
        r#"
        SELECT id, org_id, name, runtime_key, signing_credential_name, enabled,
               created_by, created_at, updated_at
        FROM external_runtime_connections
        WHERE org_id = $1
        ORDER BY name ASC
        LIMIT 100
        "#,
    )
    .bind(org_id)
    .fetch_all(pool)
    .await
}

pub async fn get_external_runtime_connection(
    pool: &PgPool,
    org_id: &str,
    id: &str,
) -> Result<Option<ExternalRuntimeConnectionRow>, sqlx::Error> {
    sqlx::query_as::<_, ExternalRuntimeConnectionRow>(
        r#"
        SELECT id, org_id, name, runtime_key, signing_credential_name, enabled,
               created_by, created_at, updated_at
        FROM external_runtime_connections
        WHERE org_id = $1 AND id = $2
        "#,
    )
    .bind(org_id)
    .bind(id)
    .fetch_optional(pool)
    .await
}

pub async fn get_external_runtime_connection_for_callback(
    pool: &PgPool,
    id: &str,
) -> Result<Option<ExternalRuntimeConnectionRow>, sqlx::Error> {
    sqlx::query_as::<_, ExternalRuntimeConnectionRow>(
        r#"
        SELECT id, org_id, name, runtime_key, signing_credential_name, enabled,
               created_by, created_at, updated_at
        FROM external_runtime_connections
        WHERE id = $1
        "#,
    )
    .bind(id)
    .fetch_optional(pool)
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn insert_external_runtime_connection(
    pool: &PgPool,
    id: &str,
    org_id: &str,
    name: &str,
    runtime_key: &str,
    signing_credential_name: &str,
    enabled: bool,
    created_by: &str,
) -> Result<ExternalRuntimeConnectionRow, sqlx::Error> {
    sqlx::query_as::<_, ExternalRuntimeConnectionRow>(
        r#"
        INSERT INTO external_runtime_connections (id, org_id, name, runtime_key,
                                                  signing_credential_name, enabled, created_by)
        VALUES ($1, $2, $3, $4, $5, $6, $7)
        RETURNING id, org_id, name, runtime_key, signing_credential_name, enabled,
                  created_by, created_at, updated_at
        "#,
    )
    .bind(id)
    .bind(org_id)
    .bind(name)
    .bind(runtime_key)
    .bind(signing_credential_name)
    .bind(enabled)
    .bind(created_by)
    .fetch_one(pool)
    .await
}

pub async fn update_external_runtime_connection(
    pool: &PgPool,
    org_id: &str,
    id: &str,
    name: &str,
    runtime_key: &str,
    signing_credential_name: &str,
    enabled: bool,
) -> Result<Option<ExternalRuntimeConnectionRow>, sqlx::Error> {
    sqlx::query_as::<_, ExternalRuntimeConnectionRow>(
        r#"
        UPDATE external_runtime_connections
        SET name = $3, runtime_key = $4, signing_credential_name = $5, enabled = $6,
            updated_at = now()
        WHERE org_id = $1 AND id = $2
        RETURNING id, org_id, name, runtime_key, signing_credential_name, enabled,
                  created_by, created_at, updated_at
        "#,
    )
    .bind(org_id)
    .bind(id)
    .bind(name)
    .bind(runtime_key)
    .bind(signing_credential_name)
    .bind(enabled)
    .fetch_optional(pool)
    .await
}

pub async fn delete_external_runtime_connection(
    pool: &PgPool,
    org_id: &str,
    id: &str,
) -> Result<Option<ExternalRuntimeConnectionRow>, sqlx::Error> {
    sqlx::query_as::<_, ExternalRuntimeConnectionRow>(
        r#"
        DELETE FROM external_runtime_connections
        WHERE org_id = $1 AND id = $2
        RETURNING id, org_id, name, runtime_key, signing_credential_name, enabled,
                  created_by, created_at, updated_at
        "#,
    )
    .bind(org_id)
    .bind(id)
    .fetch_optional(pool)
    .await
}

pub async fn list_external_workflows(
    pool: &PgPool,
    org_id: &str,
) -> Result<Vec<ExternalWorkflowRow>, sqlx::Error> {
    sqlx::query_as::<_, ExternalWorkflowRow>(
        r#"
        SELECT id, org_id, connection_id, external_workflow_id, name, version,
               snapshot_json, evidence_json, last_sequence, last_event_id,
               last_observed_at, created_at, updated_at
        FROM external_workflows
        WHERE org_id = $1
        ORDER BY last_observed_at DESC NULLS LAST, external_workflow_id ASC
        LIMIT 100
        "#,
    )
    .bind(org_id)
    .fetch_all(pool)
    .await
}

pub async fn list_external_runs(
    pool: &PgPool,
    org_id: &str,
) -> Result<Vec<ExternalRunRow>, sqlx::Error> {
    sqlx::query_as::<_, ExternalRunRow>(
        r#"
        SELECT id, org_id, connection_id, external_workflow_id, external_run_id, status,
               started_at, completed_at, snapshot_json, evidence_json, last_sequence,
               last_event_id, last_observed_at, created_at, updated_at
        FROM external_runs
        WHERE org_id = $1
        ORDER BY last_observed_at DESC NULLS LAST, created_at DESC
        LIMIT 100
        "#,
    )
    .bind(org_id)
    .fetch_all(pool)
    .await
}

pub async fn list_external_run_steps(
    pool: &PgPool,
    org_id: &str,
) -> Result<Vec<ExternalRunStepRow>, sqlx::Error> {
    sqlx::query_as::<_, ExternalRunStepRow>(
        r#"
        SELECT id, org_id, connection_id, external_workflow_id, external_run_id,
               external_step_id, name, status, attempt, started_at, completed_at,
               snapshot_json, evidence_json, last_sequence, last_event_id,
               last_observed_at, created_at, updated_at
        FROM external_run_steps
        WHERE org_id = $1
        ORDER BY last_observed_at DESC NULLS LAST, created_at DESC
        LIMIT 200
        "#,
    )
    .bind(org_id)
    .fetch_all(pool)
    .await
}

pub async fn list_external_recovery_cases(
    pool: &PgPool,
    org_id: &str,
) -> Result<Vec<ExternalRecoveryCaseRow>, sqlx::Error> {
    sqlx::query_as::<_, ExternalRecoveryCaseRow>(
        r#"
        SELECT id, org_id, connection_id, subject_key, subject_kind, external_workflow_id,
               external_run_id, external_step_id, state, failure_snapshot_json, evidence_json,
               first_detected_at, last_observed_at, observed_recovered_at, last_sequence,
               last_event_id, created_at, updated_at
        FROM external_recovery_cases
        WHERE org_id = $1
        ORDER BY CASE WHEN state = 'detected' THEN 0 ELSE 1 END, last_observed_at DESC
        LIMIT 200
        "#,
    )
    .bind(org_id)
    .fetch_all(pool)
    .await
}

#[derive(Debug, Clone)]
pub struct ExternalEventRecordInput {
    pub receipt_id: String,
    pub placeholder_wf_id: String,
    pub placeholder_run_id: String,
    pub projection_id: String,
    pub case_id: String,
    pub org_id: String,
    pub connection_id: String,
    pub event_id: String,
    pub source: String,
    pub event_type: String,
    pub subject: Option<String>,
    pub event_time: DateTime<Utc>,
    pub sequence: i64,
    pub attempt: i32,
    pub payload_json: Value,
    pub snapshot_json: Value,
    pub evidence_json: Value,
    pub external_workflow_id: String,
    pub external_run_id: String,
    pub external_step_id: String,
    pub name: String,
    pub version: Option<String>,
    pub status: String,
    pub started_at: Option<DateTime<Utc>>,
    pub completed_at: Option<DateTime<Utc>>,
    pub received_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub enum ExternalRecordOutcome {
    ConnectionNotFound,
    Duplicate {
        event_id: String,
        received_at: DateTime<Utc>,
        prior_state: String,
    },
    Recorded {
        event_id: String,
        received_at: DateTime<Utc>,
        projection_state: String,
    },
}

#[derive(FromRow)]
struct ReceiptRow {
    event_id: String,
    projection_state: String,
    received_at: DateTime<Utc>,
}

pub async fn record_external_runtime_event(
    pool: &PgPool,
    input: &ExternalEventRecordInput,
) -> Result<ExternalRecordOutcome, sqlx::Error> {
    let mut tx = pool.begin().await?;

    let active: Option<(String,)> = sqlx::query_as(
        "SELECT id FROM external_runtime_connections WHERE id = $1 AND org_id = $2 AND enabled = true",
    )
    .bind(&input.connection_id)
    .bind(&input.org_id)
    .fetch_optional(&mut *tx)
    .await?;
    if active.is_none() {
        return Ok(ExternalRecordOutcome::ConnectionNotFound);
    }

    let inserted = sqlx::query(
        r#"
        INSERT INTO external_runtime_events (id, org_id, connection_id, event_id, source,
                                             event_type, subject, event_time, sequence,
                                             payload_json, projection_state, received_at)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, 'pending', $11)
        ON CONFLICT (connection_id, source, event_id) DO NOTHING
        "#,
    )
    .bind(&input.receipt_id)
    .bind(&input.org_id)
    .bind(&input.connection_id)
    .bind(&input.event_id)
    .bind(&input.source)
    .bind(&input.event_type)
    .bind(&input.subject)
    .bind(input.event_time)
    .bind(input.sequence)
    .bind(Json(&input.payload_json))
    .bind(input.received_at)
    .execute(&mut *tx)
    .await?;

    if inserted.rows_affected() == 0 {
        let existing: ReceiptRow = sqlx::query_as(
            r#"
            SELECT event_id, projection_state, received_at
            FROM external_runtime_events
            WHERE connection_id = $1 AND source = $2 AND event_id = $3
            "#,
        )
        .bind(&input.connection_id)
        .bind(&input.source)
        .bind(&input.event_id)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        return Ok(ExternalRecordOutcome::Duplicate {
            event_id: existing.event_id,
            received_at: existing.received_at,
            prior_state: existing.projection_state,
        });
    }

    let projection_state = match input.event_type.as_str() {
        "io.janusly.external.workflow.observed" => {
            let applied = sqlx::query(
                r#"
                INSERT INTO external_workflows (id, org_id, connection_id, external_workflow_id,
                                                name, version, snapshot_json, evidence_json,
                                                last_sequence, last_event_id, last_observed_at)
                VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
                ON CONFLICT (connection_id, external_workflow_id) DO UPDATE SET
                  name = excluded.name, version = excluded.version,
                  snapshot_json = excluded.snapshot_json, evidence_json = excluded.evidence_json,
                  last_sequence = excluded.last_sequence, last_event_id = excluded.last_event_id,
                  last_observed_at = excluded.last_observed_at, updated_at = now()
                WHERE external_workflows.last_sequence < excluded.last_sequence
                "#,
            )
            .bind(&input.projection_id)
            .bind(&input.org_id)
            .bind(&input.connection_id)
            .bind(&input.external_workflow_id)
            .bind(&input.name)
            .bind(&input.version)
            .bind(Json(&input.snapshot_json))
            .bind(Json(&input.evidence_json))
            .bind(input.sequence)
            .bind(&input.event_id)
            .bind(input.event_time)
            .execute(&mut *tx)
            .await?;
            if applied.rows_affected() > 0 {
                "applied"
            } else {
                "stale"
            }
        }
        "io.janusly.external.run.observed" => {
            sqlx::query(
                r#"
                INSERT INTO external_workflows (id, org_id, connection_id, external_workflow_id,
                                                name, evidence_json, last_sequence)
                VALUES ($1, $2, $3, $4, $4, '[]'::jsonb, -1)
                ON CONFLICT (connection_id, external_workflow_id) DO NOTHING
                "#,
            )
            .bind(&input.placeholder_wf_id)
            .bind(&input.org_id)
            .bind(&input.connection_id)
            .bind(&input.external_workflow_id)
            .execute(&mut *tx)
            .await?;

            let applied = sqlx::query(
                r#"
                INSERT INTO external_runs (id, org_id, connection_id, external_workflow_id,
                                           external_run_id, status, started_at, completed_at,
                                           snapshot_json, evidence_json, last_sequence,
                                           last_event_id, last_observed_at)
                VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)
                ON CONFLICT (connection_id, external_run_id) DO UPDATE SET
                  external_workflow_id = excluded.external_workflow_id, status = excluded.status,
                  started_at = excluded.started_at, completed_at = excluded.completed_at,
                  snapshot_json = excluded.snapshot_json, evidence_json = excluded.evidence_json,
                  last_sequence = excluded.last_sequence, last_event_id = excluded.last_event_id,
                  last_observed_at = excluded.last_observed_at, updated_at = now()
                WHERE external_runs.last_sequence < excluded.last_sequence
                "#,
            )
            .bind(&input.projection_id)
            .bind(&input.org_id)
            .bind(&input.connection_id)
            .bind(&input.external_workflow_id)
            .bind(&input.external_run_id)
            .bind(&input.status)
            .bind(input.started_at)
            .bind(input.completed_at)
            .bind(Json(&input.snapshot_json))
            .bind(Json(&input.evidence_json))
            .bind(input.sequence)
            .bind(&input.event_id)
            .bind(input.event_time)
            .execute(&mut *tx)
            .await?;

            if applied.rows_affected() == 0 {
                "stale"
            } else {
                project_external_recovery_case(&mut tx, input).await?;
                "applied"
            }
        }
        _ => {
            sqlx::query(
                r#"
                INSERT INTO external_workflows (id, org_id, connection_id, external_workflow_id,
                                                name, evidence_json, last_sequence)
                VALUES ($1, $2, $3, $4, $4, '[]'::jsonb, -1)
                ON CONFLICT (connection_id, external_workflow_id) DO NOTHING
                "#,
            )
            .bind(&input.placeholder_wf_id)
            .bind(&input.org_id)
            .bind(&input.connection_id)
            .bind(&input.external_workflow_id)
            .execute(&mut *tx)
            .await?;

            sqlx::query(
                r#"
                INSERT INTO external_runs (id, org_id, connection_id, external_workflow_id,
                                           external_run_id, status, evidence_json, last_sequence)
                VALUES ($1, $2, $3, $4, $5, 'unknown', '[]'::jsonb, -1)
                ON CONFLICT (connection_id, external_run_id) DO NOTHING
                "#,
            )
            .bind(&input.placeholder_run_id)
            .bind(&input.org_id)
            .bind(&input.connection_id)
            .bind(&input.external_workflow_id)
            .bind(&input.external_run_id)
            .execute(&mut *tx)
            .await?;

            let applied = sqlx::query(
                r#"
                INSERT INTO external_run_steps (id, org_id, connection_id, external_workflow_id,
                                                external_run_id, external_step_id, name, status,
                                                attempt, started_at, completed_at, snapshot_json,
                                                evidence_json, last_sequence, last_event_id,
                                                last_observed_at)
                VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16)
                ON CONFLICT (connection_id, external_run_id, external_step_id) DO UPDATE SET
                  external_workflow_id = excluded.external_workflow_id, name = excluded.name,
                  status = excluded.status, attempt = excluded.attempt,
                  started_at = excluded.started_at, completed_at = excluded.completed_at,
                  snapshot_json = excluded.snapshot_json, evidence_json = excluded.evidence_json,
                  last_sequence = excluded.last_sequence, last_event_id = excluded.last_event_id,
                  last_observed_at = excluded.last_observed_at, updated_at = now()
                WHERE external_run_steps.last_sequence < excluded.last_sequence
                "#,
            )
            .bind(&input.projection_id)
            .bind(&input.org_id)
            .bind(&input.connection_id)
            .bind(&input.external_workflow_id)
            .bind(&input.external_run_id)
            .bind(&input.external_step_id)
            .bind(&input.name)
            .bind(&input.status)
            .bind(input.attempt)
            .bind(input.started_at)
            .bind(input.completed_at)
            .bind(Json(&input.snapshot_json))
            .bind(Json(&input.evidence_json))
            .bind(input.sequence)
            .bind(&input.event_id)
            .bind(input.event_time)
            .execute(&mut *tx)
            .await?;

            if applied.rows_affected() == 0 {
                "stale"
            } else {
                project_external_recovery_case(&mut tx, input).await?;
                "applied"
            }
        }
    };

    sqlx::query("UPDATE external_runtime_events SET projection_state = $2 WHERE id = $1")
        .bind(&input.receipt_id)
        .bind(projection_state)
        .execute(&mut *tx)
        .await?;

    tx.commit().await?;
    Ok(ExternalRecordOutcome::Recorded {
        event_id: input.event_id.clone(),
        received_at: input.received_at,
        projection_state: projection_state.to_owned(),
    })
}

async fn project_external_recovery_case(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    input: &ExternalEventRecordInput,
) -> Result<(), sqlx::Error> {
    let (subject_kind, subject_key, step_id) =
        if input.event_type == "io.janusly.external.step.observed" {
            (
                "step",
                format!("step:{}:{}", input.external_run_id, input.external_step_id),
                Some(input.external_step_id.as_str()),
            )
        } else {
            ("run", format!("run:{}", input.external_run_id), None)
        };

    match input.status.as_str() {
        "failed" => {
            sqlx::query(
                r#"
                INSERT INTO external_recovery_cases (id, org_id, connection_id, subject_key,
                                                     subject_kind, external_workflow_id,
                                                     external_run_id, external_step_id, state,
                                                     failure_snapshot_json, evidence_json,
                                                     first_detected_at, last_observed_at,
                                                     observed_recovered_at, last_sequence,
                                                     last_event_id)
                VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 'detected', $9, $10, $11, $11, NULL, $12, $13)
                ON CONFLICT (connection_id, subject_key) DO UPDATE SET
                  state = 'detected', failure_snapshot_json = excluded.failure_snapshot_json,
                  evidence_json = excluded.evidence_json, last_observed_at = excluded.last_observed_at,
                  observed_recovered_at = NULL, last_sequence = excluded.last_sequence,
                  last_event_id = excluded.last_event_id, updated_at = now()
                WHERE external_recovery_cases.last_sequence < excluded.last_sequence
                "#,
            )
            .bind(&input.case_id)
            .bind(&input.org_id)
            .bind(&input.connection_id)
            .bind(&subject_key)
            .bind(subject_kind)
            .bind(&input.external_workflow_id)
            .bind(&input.external_run_id)
            .bind(step_id)
            .bind(Json(&input.snapshot_json))
            .bind(Json(&input.evidence_json))
            .bind(input.event_time)
            .bind(input.sequence)
            .bind(&input.event_id)
            .execute(&mut **tx)
            .await?;
        }
        "succeeded" => {
            sqlx::query(
                r#"
                UPDATE external_recovery_cases
                SET state = 'observed_recovered', evidence_json = $5, last_observed_at = $6,
                    observed_recovered_at = $6, last_sequence = $4, last_event_id = $7,
                    updated_at = now()
                WHERE org_id = $1 AND connection_id = $2 AND subject_key = $3 AND last_sequence < $4
                "#,
            )
            .bind(&input.org_id)
            .bind(&input.connection_id)
            .bind(&subject_key)
            .bind(input.sequence)
            .bind(Json(&input.evidence_json))
            .bind(input.event_time)
            .bind(&input.event_id)
            .execute(&mut **tx)
            .await?;
        }
        _ => {}
    }
    Ok(())
}
