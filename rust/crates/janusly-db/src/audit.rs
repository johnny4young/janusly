use chrono::{DateTime, Utc};
use serde_json::value::RawValue;
use sqlx::types::Json;
use sqlx::{FromRow, PgPool};

#[derive(Debug, Clone, FromRow)]
pub struct AuditLogRow {
    pub id: String,
    pub org_id: String,
    pub user_id: Option<String>,
    pub action: String,
    pub target_type: Option<String>,
    pub target_id: Option<String>,
    pub metadata: Option<Json<Box<RawValue>>>,
    pub created_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct AuditToolCallsRow {
    pub calls: i32,
    pub writes: i32,
    pub refused: i32,
}

#[derive(Debug, Clone, FromRow)]
pub struct AuditAICallsRow {
    pub calls: i32,
    pub refused: i32,
}

pub struct QueryAuditLogsParams<'a> {
    pub org_id: &'a str,
    pub action_prefix: Option<&'a str>,
    pub actor: Option<&'a str>,
    pub since: Option<DateTime<Utc>>,
    pub before_created_at: DateTime<Utc>,
    pub before_id: &'a str,
    pub page_limit: i32,
}

pub async fn query_audit_logs(
    pool: &PgPool,
    params: QueryAuditLogsParams<'_>,
) -> Result<Vec<AuditLogRow>, sqlx::Error> {
    sqlx::query_as::<_, AuditLogRow>(
        r#"
        SELECT id, org_id, user_id, action, target_type, target_id, metadata, created_at
        FROM audit_logs
        WHERE org_id = $1
          AND ($2::text IS NULL OR action LIKE replace(replace(replace($2::text, '\', '\\'), '%', '\%'), '_', '\_') || '%')
          AND ($3::text IS NULL OR user_id = $3::text)
          AND ($4::timestamptz IS NULL OR created_at >= $4::timestamptz)
          AND (created_at < $5::timestamptz
               OR (created_at = $5::timestamptz AND id < $6::text))
        ORDER BY created_at DESC, id DESC
        LIMIT $7
        "#,
    )
    .bind(params.org_id)
    .bind(params.action_prefix)
    .bind(params.actor)
    .bind(params.since)
    .bind(params.before_created_at)
    .bind(params.before_id)
    .bind(params.page_limit)
    .fetch_all(pool)
    .await
}

pub async fn count_audit_tool_calls(
    pool: &PgPool,
    org_id: &str,
    actor: &str,
    since: DateTime<Utc>,
    until: DateTime<Utc>,
) -> Result<AuditToolCallsRow, sqlx::Error> {
    sqlx::query_as::<_, AuditToolCallsRow>(
        r#"
        SELECT count(*)::int AS calls,
          count(*) FILTER (WHERE metadata->>'write' = 'true' AND metadata->>'allowed' = 'true')::int AS writes,
          count(*) FILTER (WHERE metadata->>'allowed' = 'false')::int AS refused
        FROM audit_logs
        WHERE org_id = $1 AND user_id = $2::text AND action = 'mcp.tool.invoked'
          AND created_at >= $3 AND created_at < $4
        "#,
    )
    .bind(org_id)
    .bind(actor)
    .bind(since)
    .bind(until)
    .fetch_one(pool)
    .await
}

pub async fn count_audit_ai_calls(
    pool: &PgPool,
    org_id: &str,
    action_prefix: &str,
    since: DateTime<Utc>,
    until: DateTime<Utc>,
) -> Result<AuditAICallsRow, sqlx::Error> {
    sqlx::query_as::<_, AuditAICallsRow>(
        r#"
        SELECT count(*) FILTER (WHERE action NOT IN ('ai.generation.candidates_backoff', 'ai.workflow.proposal_guarded'))::int AS calls,
          count(*) FILTER (WHERE action = 'ai.workflow.proposal_guarded')::int AS refused
        FROM audit_logs
        WHERE org_id = $1 AND action LIKE $2::text || '%'
          AND created_at >= $3 AND created_at < $4
        "#,
    )
    .bind(org_id)
    .bind(action_prefix)
    .bind(since)
    .bind(until)
    .fetch_one(pool)
    .await
}
