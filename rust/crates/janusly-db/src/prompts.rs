use chrono::{DateTime, Utc};
use sqlx::types::Json;
use sqlx::PgPool;

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct PromptRow {
    pub id: String,
    pub org_id: String,
    pub name: String,
    pub description: Option<String>,
    pub pinned_version_id: Option<String>,
    pub created_by: Option<String>,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct PromptVersionRow {
    pub id: String,
    pub org_id: String,
    pub prompt_id: String,
    pub version: i32,
    pub template_text: String,
    pub variables: Json<Box<serde_json::value::RawValue>>,
    pub status: String,
    pub created_by: Option<String>,
    pub created_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ConfidenceCalibrationRow {
    pub id: String,
    pub org_id: String,
    pub approach_label: String,
    pub accept_rate: f32,
    pub sample_size: i32,
    pub curve_slope: f32,
    pub curve_intercept: f32,
    pub last_computed_at: DateTime<Utc>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct HandoffRow {
    pub id: String,
    pub org_id: String,
    pub kind: String,
    pub from_actor: String,
    pub requested_by: String,
    pub question: String,
    pub context: Json<serde_json::Value>,
    pub workflow_id: Option<String>,
    pub draft_name: Option<String>,
    pub status: String,
    pub answered_by: Option<String>,
    pub answer: Option<String>,
    pub answered_at: Option<DateTime<Utc>>,
    pub outcome: Option<Json<Box<serde_json::value::RawValue>>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct UsageCostModelRow {
    pub provider: String,
    pub model: String,
    pub without_run: bool,
    pub calls: i64,
    pub simulated_calls: i64,
    pub priced_calls: i64,
    pub cost_usd: f64,
    pub input_tokens: f64,
    pub cached_input_tokens: f64,
    pub cache_creation_input_tokens: f64,
    pub output_tokens: f64,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct UsageCostStepRow {
    pub run_id: String,
    pub node_id: String,
    pub provider: String,
    pub model: String,
    pub oldest_at: DateTime<Utc>,
    pub calls: i64,
    pub simulated_calls: i64,
    pub priced_calls: i64,
    pub cost_usd: f64,
    pub input_tokens: f64,
    pub cached_input_tokens: f64,
    pub cache_creation_input_tokens: f64,
    pub output_tokens: f64,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct UsageCostRunRow {
    pub id: String,
    pub workflow_name: String,
}

pub async fn list_prompts(
    pool: &PgPool,
    org_id: &str,
    limit: i32,
) -> Result<Vec<PromptRow>, sqlx::Error> {
    sqlx::query_as::<_, PromptRow>(
        "SELECT id, org_id, name, description, pinned_version_id, created_by, created_at, updated_at \
         FROM prompts WHERE org_id = $1 ORDER BY created_at DESC, id DESC LIMIT $2",
    )
    .bind(org_id)
    .bind(i64::from(limit))
    .fetch_all(pool)
    .await
}

pub async fn get_prompt_by_name(
    pool: &PgPool,
    org_id: &str,
    name: &str,
) -> Result<Option<PromptRow>, sqlx::Error> {
    sqlx::query_as::<_, PromptRow>(
        "SELECT id, org_id, name, description, pinned_version_id, created_by, created_at, updated_at \
         FROM prompts WHERE org_id = $1 AND name = $2",
    )
    .bind(org_id)
    .bind(name)
    .fetch_optional(pool)
    .await
}

pub async fn insert_prompt(
    pool: &PgPool,
    id: &str,
    org_id: &str,
    name: &str,
    description: Option<&str>,
    created_by: Option<&str>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO prompts (id, org_id, name, description, created_by) \
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(id)
    .bind(org_id)
    .bind(name)
    .bind(description)
    .bind(created_by)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn next_prompt_version_number(
    pool: &PgPool,
    org_id: &str,
    prompt_id: &str,
) -> Result<i32, sqlx::Error> {
    sqlx::query_scalar::<_, i32>(
        "SELECT (COALESCE(max(version), 0) + 1)::int FROM prompt_versions \
         WHERE org_id = $1 AND prompt_id = $2",
    )
    .bind(org_id)
    .bind(prompt_id)
    .fetch_one(pool)
    .await
}

pub struct NewPromptVersion<'a> {
    pub id: &'a str,
    pub org_id: &'a str,
    pub prompt_id: &'a str,
    pub version: i32,
    pub template_text: &'a str,
    pub variables_json: &'a serde_json::Value,
    pub created_by: Option<&'a str>,
}

pub async fn insert_prompt_version(
    pool: &PgPool,
    params: NewPromptVersion<'_>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO prompt_versions (id, org_id, prompt_id, version, template_text, variables, created_by) \
         VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(params.id)
    .bind(params.org_id)
    .bind(params.prompt_id)
    .bind(params.version)
    .bind(params.template_text)
    .bind(Json(params.variables_json))
    .bind(params.created_by)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn get_prompt_version_by_id(
    pool: &PgPool,
    org_id: &str,
    id: &str,
) -> Result<Option<PromptVersionRow>, sqlx::Error> {
    sqlx::query_as::<_, PromptVersionRow>(
        "SELECT id, org_id, prompt_id, version, template_text, variables, status, created_by, created_at \
         FROM prompt_versions WHERE org_id = $1 AND id = $2",
    )
    .bind(org_id)
    .bind(id)
    .fetch_optional(pool)
    .await
}

pub async fn get_prompt_version_by_number(
    pool: &PgPool,
    org_id: &str,
    prompt_id: &str,
    version: i32,
) -> Result<Option<PromptVersionRow>, sqlx::Error> {
    sqlx::query_as::<_, PromptVersionRow>(
        "SELECT id, org_id, prompt_id, version, template_text, variables, status, created_by, created_at \
         FROM prompt_versions WHERE org_id = $1 AND prompt_id = $2 AND version = $3",
    )
    .bind(org_id)
    .bind(prompt_id)
    .bind(version)
    .fetch_optional(pool)
    .await
}

pub async fn pin_prompt_version(
    pool: &PgPool,
    org_id: &str,
    prompt_id: &str,
    version_id: &str,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        "UPDATE prompts SET pinned_version_id = $3, updated_at = now() \
         WHERE org_id = $1 AND id = $2",
    )
    .bind(org_id)
    .bind(prompt_id)
    .bind(version_id)
    .execute(pool)
    .await?;
    Ok(res.rows_affected())
}

pub async fn list_confidence_calibrations(
    pool: &PgPool,
    org_id: &str,
) -> Result<Vec<ConfidenceCalibrationRow>, sqlx::Error> {
    sqlx::query_as::<_, ConfidenceCalibrationRow>(
        "SELECT id, org_id, approach_label, accept_rate, sample_size, curve_slope, \
                curve_intercept, last_computed_at \
         FROM confidence_calibrations \
         WHERE org_id = $1 \
         ORDER BY approach_label",
    )
    .bind(org_id)
    .fetch_all(pool)
    .await
}

pub async fn get_memory_consent_revoked_at(
    pool: &PgPool,
    org_id: &str,
) -> Result<Option<Option<DateTime<Utc>>>, sqlx::Error> {
    sqlx::query_scalar::<_, Option<DateTime<Utc>>>(
        "SELECT updated_at FROM org_configs \
         WHERE org_id = $1 AND key = 'memory.enabled' AND value_json = 'false'::jsonb",
    )
    .bind(org_id)
    .fetch_optional(pool)
    .await
}

pub async fn count_memory_entries_for_org(
    pool: &PgPool,
    org_id: &str,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar::<_, i64>("SELECT count(*)::int8 FROM memory_entries WHERE org_id = $1")
        .bind(org_id)
        .fetch_one(pool)
        .await
}

pub async fn get_handoff(
    pool: &PgPool,
    org_id: &str,
    handoff_id: &str,
) -> Result<Option<HandoffRow>, sqlx::Error> {
    sqlx::query_as::<_, HandoffRow>(
        "SELECT id, org_id, kind, from_actor, requested_by, question, context, \
                workflow_id, draft_name, status, answered_by, answer, answered_at, outcome, created_at \
         FROM handoffs WHERE org_id = $1 AND id = $2",
    )
    .bind(org_id)
    .bind(handoff_id)
    .fetch_optional(pool)
    .await
}

pub async fn list_usage_cost_models(
    pool: &PgPool,
    org_id: &str,
    since: DateTime<Utc>,
) -> Result<Vec<UsageCostModelRow>, sqlx::Error> {
    sqlx::query_as::<_, UsageCostModelRow>(
        "SELECT \
           (CASE WHEN jsonb_typeof(metadata->'provider') = 'string' THEN metadata->>'provider' ELSE 'unknown' END)::text AS provider, \
           (CASE WHEN jsonb_typeof(metadata->'model') = 'string' THEN metadata->>'model' ELSE 'unknown' END)::text AS model, \
           (run_id IS NULL OR run_id = '')::boolean AS without_run, \
           count(*)::bigint AS calls, \
           count(*) FILTER (WHERE metadata->'providerSimulated' = 'true'::jsonb)::bigint AS simulated_calls, \
           count(*) FILTER (WHERE jsonb_typeof(metadata->'costUsd') = 'number' \
             AND metadata->'providerSimulated' IS DISTINCT FROM 'true'::jsonb)::bigint AS priced_calls, \
           coalesce(sum(greatest((metadata->>'costUsd')::double precision, 0)) \
             FILTER (WHERE jsonb_typeof(metadata->'costUsd') = 'number' \
               AND metadata->'providerSimulated' IS DISTINCT FROM 'true'::jsonb), 0)::double precision AS cost_usd, \
           sum(CASE WHEN jsonb_typeof(metadata->'inputTokens') = 'number' AND metadata->'providerSimulated' IS DISTINCT FROM 'true'::jsonb \
             THEN greatest((metadata->>'inputTokens')::double precision, 0) ELSE 0 END)::double precision AS input_tokens, \
           sum(CASE WHEN jsonb_typeof(metadata->'cachedInputTokens') = 'number' AND metadata->'providerSimulated' IS DISTINCT FROM 'true'::jsonb \
             THEN greatest((metadata->>'cachedInputTokens')::double precision, 0) ELSE 0 END)::double precision AS cached_input_tokens, \
           sum(CASE WHEN jsonb_typeof(metadata->'cacheCreationInputTokens') = 'number' AND metadata->'providerSimulated' IS DISTINCT FROM 'true'::jsonb \
             THEN greatest((metadata->>'cacheCreationInputTokens')::double precision, 0) ELSE 0 END)::double precision AS cache_creation_input_tokens, \
           sum(CASE WHEN jsonb_typeof(metadata->'outputTokens') = 'number' AND metadata->'providerSimulated' IS DISTINCT FROM 'true'::jsonb \
             THEN greatest((metadata->>'outputTokens')::double precision, 0) ELSE 0 END)::double precision AS output_tokens \
         FROM usage_events \
         WHERE org_id = $1 AND metric = 'llm.completion' AND created_at >= $2 \
         GROUP BY 1, 2, 3 \
         ORDER BY 1, 2, 3",
    )
    .bind(org_id)
    .bind(since)
    .fetch_all(pool)
    .await
}

pub async fn list_usage_cost_steps(
    pool: &PgPool,
    org_id: &str,
    since: DateTime<Utc>,
    row_cap: i64,
    model_filter: Option<&str>,
) -> Result<Vec<UsageCostStepRow>, sqlx::Error> {
    sqlx::query_as::<_, UsageCostStepRow>(
        "WITH slice AS ( \
           SELECT run_id, metadata, created_at FROM usage_events \
           WHERE org_id = $1 AND metric = 'llm.completion' \
             AND created_at >= $2 \
             AND run_id <> '' \
             AND ($4::text IS NULL OR (CASE WHEN jsonb_typeof(metadata->'model') = 'string' THEN metadata->>'model' ELSE 'unknown' END)::text = $4::text) \
           ORDER BY created_at DESC NULLS LAST \
           LIMIT $3 \
         ) \
         SELECT \
           run_id::text AS run_id, \
           (CASE WHEN jsonb_typeof(metadata->'nodeId') = 'string' THEN metadata->>'nodeId' ELSE '' END)::text AS node_id, \
           (CASE WHEN jsonb_typeof(metadata->'provider') = 'string' THEN metadata->>'provider' ELSE 'unknown' END)::text AS provider, \
           (CASE WHEN jsonb_typeof(metadata->'model') = 'string' THEN metadata->>'model' ELSE 'unknown' END)::text AS model, \
           min(created_at)::timestamptz AS oldest_at, \
           count(*)::bigint AS calls, \
           count(*) FILTER (WHERE metadata->'providerSimulated' = 'true'::jsonb)::bigint AS simulated_calls, \
           count(*) FILTER (WHERE jsonb_typeof(metadata->'costUsd') = 'number' \
             AND metadata->'providerSimulated' IS DISTINCT FROM 'true'::jsonb)::bigint AS priced_calls, \
           coalesce(sum(greatest((metadata->>'costUsd')::double precision, 0)) \
             FILTER (WHERE jsonb_typeof(metadata->'costUsd') = 'number' \
               AND metadata->'providerSimulated' IS DISTINCT FROM 'true'::jsonb), 0)::double precision AS cost_usd, \
           sum(CASE WHEN jsonb_typeof(metadata->'inputTokens') = 'number' AND metadata->'providerSimulated' IS DISTINCT FROM 'true'::jsonb \
             THEN greatest((metadata->>'inputTokens')::double precision, 0) ELSE 0 END)::double precision AS input_tokens, \
           sum(CASE WHEN jsonb_typeof(metadata->'cachedInputTokens') = 'number' AND metadata->'providerSimulated' IS DISTINCT FROM 'true'::jsonb \
             THEN greatest((metadata->>'cachedInputTokens')::double precision, 0) ELSE 0 END)::double precision AS cached_input_tokens, \
           sum(CASE WHEN jsonb_typeof(metadata->'cacheCreationInputTokens') = 'number' AND metadata->'providerSimulated' IS DISTINCT FROM 'true'::jsonb \
             THEN greatest((metadata->>'cacheCreationInputTokens')::double precision, 0) ELSE 0 END)::double precision AS cache_creation_input_tokens, \
           sum(CASE WHEN jsonb_typeof(metadata->'outputTokens') = 'number' AND metadata->'providerSimulated' IS DISTINCT FROM 'true'::jsonb \
             THEN greatest((metadata->>'outputTokens')::double precision, 0) ELSE 0 END)::double precision AS output_tokens \
         FROM slice \
         GROUP BY 1, 2, 3, 4 \
         ORDER BY 1, 2, 3, 4",
    )
    .bind(org_id)
    .bind(since)
    .bind(row_cap)
    .bind(model_filter)
    .fetch_all(pool)
    .await
}

pub async fn list_usage_cost_runs(
    pool: &PgPool,
    org_id: &str,
    run_ids: &[String],
) -> Result<Vec<UsageCostRunRow>, sqlx::Error> {
    if run_ids.is_empty() {
        return Ok(Vec::new());
    }
    sqlx::query_as::<_, UsageCostRunRow>(
        "SELECT r.id, coalesce(w.name, r.input_json->'workflow'->>'name', '')::text AS workflow_name \
         FROM runs r \
         LEFT JOIN workflows w ON w.id = r.workflow_id AND w.org_id = r.org_id \
         WHERE r.org_id = $1 AND r.id = ANY($2)",
    )
    .bind(org_id)
    .bind(run_ids)
    .fetch_all(pool)
    .await
}
