use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::types::Json;
use sqlx::{FromRow, PgPool, Postgres, Transaction};

#[derive(Debug, Clone, FromRow)]
pub struct AgentClientRow {
    pub id: String,
    pub org_id: String,
    pub name: String,
    pub capabilities: Vec<String>,
    pub scope_workflow_ids: Vec<String>,
    pub scope_tags: Vec<String>,
    pub token_digest: Vec<u8>,
    pub token_last4: String,
    pub rate_limit_per_minute: i32,
    pub created_by: String,
    pub created_at: DateTime<Utc>,
    pub token_issued_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub revoked_at: Option<DateTime<Utc>>,
    pub revoked_by: Option<String>,
    pub last_used_at: Option<DateTime<Utc>>,
    pub gate_tools: Vec<String>,
    pub capture_content: bool,
    pub oauth_client_id: Option<String>,
    pub access_expires_at: Option<DateTime<Utc>>,
    pub gate_assignee: Option<String>,
    pub gate_escalate_to: Option<String>,
    pub gate_escalate_after_seconds: Option<i32>,
}

#[derive(Debug, Clone, FromRow)]
pub struct MemberRoleRow {
    pub user_id: String,
    pub role: String,
}

#[derive(Debug, Clone, FromRow)]
pub struct AgentToolCallRow {
    pub target_id: Option<String>,
    pub metadata: Option<Json<Value>>,
    pub created_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct AgentOpenRequestRow {
    pub id: String,
    pub workflow_id: String,
    pub reasons: Vec<String>,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
}

pub struct NewAgentClient<'a> {
    pub id: &'a str,
    pub org_id: &'a str,
    pub name: &'a str,
    pub capabilities: &'a [String],
    pub scope_workflow_ids: &'a [String],
    pub scope_tags: &'a [String],
    pub token_digest: &'a [u8],
    pub token_last4: &'a str,
    pub rate_limit_per_minute: i32,
    pub created_by: &'a str,
    pub token_issued_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub gate_tools: &'a [String],
    pub capture_content: bool,
    pub gate_assignee: Option<&'a str>,
    pub gate_escalate_to: Option<&'a str>,
    pub gate_escalate_after_seconds: Option<i32>,
}

const AGENT_CLIENT_COLS: &str = r#"
    id, org_id, name, capabilities, scope_workflow_ids, scope_tags,
    token_digest, token_last4, rate_limit_per_minute, created_by,
    created_at, token_issued_at, expires_at, revoked_at, revoked_by,
    last_used_at, gate_tools, capture_content, oauth_client_id,
    access_expires_at, gate_assignee, gate_escalate_to, gate_escalate_after_seconds
"#;

pub async fn list_agent_clients(
    pool: &PgPool,
    org_id: &str,
    before_created_at: DateTime<Utc>,
    before_id: &str,
    limit: i32,
) -> Result<Vec<AgentClientRow>, sqlx::Error> {
    let sql = format!(
        r#"
        SELECT {AGENT_CLIENT_COLS}
        FROM agent_clients
        WHERE org_id = $1
          AND (created_at, id) < ($2::timestamptz, $3::text)
        ORDER BY created_at DESC, id DESC
        LIMIT $4
        "#
    );
    sqlx::query_as::<_, AgentClientRow>(&sql)
        .bind(org_id)
        .bind(before_created_at)
        .bind(before_id)
        .bind(limit)
        .fetch_all(pool)
        .await
}

pub async fn get_agent_client(
    pool: &PgPool,
    org_id: &str,
    id: &str,
) -> Result<Option<AgentClientRow>, sqlx::Error> {
    let sql = format!(
        r#"
        SELECT {AGENT_CLIENT_COLS}
        FROM agent_clients
        WHERE org_id = $1 AND id = $2
        "#
    );
    sqlx::query_as::<_, AgentClientRow>(&sql)
        .bind(org_id)
        .bind(id)
        .fetch_optional(pool)
        .await
}

pub async fn create_agent_client(
    pool: &PgPool,
    p: NewAgentClient<'_>,
) -> Result<AgentClientRow, sqlx::Error> {
    let sql = format!(
        r#"
        INSERT INTO agent_clients (
          id, org_id, name, capabilities, scope_workflow_ids, scope_tags,
          token_digest, token_last4, rate_limit_per_minute, created_by, token_issued_at, expires_at,
          gate_tools, capture_content, gate_assignee, gate_escalate_to, gate_escalate_after_seconds
        ) VALUES (
          $1, $2, $3, $4::text[], $5::text[], $6::text[],
          $7, $8, $9, $10, $11, $12,
          $13::text[], $14, $15, $16, $17
        )
        RETURNING {AGENT_CLIENT_COLS}
        "#
    );
    sqlx::query_as::<_, AgentClientRow>(&sql)
        .bind(p.id)
        .bind(p.org_id)
        .bind(p.name)
        .bind(p.capabilities)
        .bind(p.scope_workflow_ids)
        .bind(p.scope_tags)
        .bind(p.token_digest)
        .bind(p.token_last4)
        .bind(p.rate_limit_per_minute)
        .bind(p.created_by)
        .bind(p.token_issued_at)
        .bind(p.expires_at)
        .bind(p.gate_tools)
        .bind(p.capture_content)
        .bind(p.gate_assignee)
        .bind(p.gate_escalate_to)
        .bind(p.gate_escalate_after_seconds)
        .fetch_one(pool)
        .await
}

pub async fn create_agent_client_tx(
    tx: &mut Transaction<'_, Postgres>,
    p: NewAgentClient<'_>,
) -> Result<AgentClientRow, sqlx::Error> {
    let sql = format!(
        r#"
        INSERT INTO agent_clients (
          id, org_id, name, capabilities, scope_workflow_ids, scope_tags,
          token_digest, token_last4, rate_limit_per_minute, created_by, token_issued_at, expires_at,
          gate_tools, capture_content, gate_assignee, gate_escalate_to, gate_escalate_after_seconds
        ) VALUES (
          $1, $2, $3, $4::text[], $5::text[], $6::text[],
          $7, $8, $9, $10, $11, $12,
          $13::text[], $14, $15, $16, $17
        )
        RETURNING {AGENT_CLIENT_COLS}
        "#
    );
    sqlx::query_as::<_, AgentClientRow>(&sql)
        .bind(p.id)
        .bind(p.org_id)
        .bind(p.name)
        .bind(p.capabilities)
        .bind(p.scope_workflow_ids)
        .bind(p.scope_tags)
        .bind(p.token_digest)
        .bind(p.token_last4)
        .bind(p.rate_limit_per_minute)
        .bind(p.created_by)
        .bind(p.token_issued_at)
        .bind(p.expires_at)
        .bind(p.gate_tools)
        .bind(p.capture_content)
        .bind(p.gate_assignee)
        .bind(p.gate_escalate_to)
        .bind(p.gate_escalate_after_seconds)
        .fetch_one(&mut **tx)
        .await
}

pub async fn rotate_agent_client_token(
    pool: &PgPool,
    org_id: &str,
    id: &str,
    token_digest: &[u8],
    token_last4: &str,
    token_issued_at: DateTime<Utc>,
    expires_at: DateTime<Utc>,
) -> Result<Option<AgentClientRow>, sqlx::Error> {
    let sql = format!(
        r#"
        UPDATE agent_clients
        SET token_digest = $3, token_last4 = $4,
            token_issued_at = $5, expires_at = $6
        WHERE org_id = $1 AND id = $2 AND revoked_at IS NULL
          AND expires_at > $5 AND oauth_client_id IS NULL
        RETURNING {AGENT_CLIENT_COLS}
        "#
    );
    sqlx::query_as::<_, AgentClientRow>(&sql)
        .bind(org_id)
        .bind(id)
        .bind(token_digest)
        .bind(token_last4)
        .bind(token_issued_at)
        .bind(expires_at)
        .fetch_optional(pool)
        .await
}

pub async fn revoke_agent_client(
    pool: &PgPool,
    org_id: &str,
    id: &str,
    revoked_by: &str,
) -> Result<Option<AgentClientRow>, sqlx::Error> {
    let sql = format!(
        r#"
        UPDATE agent_clients SET revoked_at = now(), revoked_by = $3::text
        WHERE org_id = $1 AND id = $2 AND revoked_at IS NULL
        RETURNING {AGENT_CLIENT_COLS}
        "#
    );
    sqlx::query_as::<_, AgentClientRow>(&sql)
        .bind(org_id)
        .bind(id)
        .bind(revoked_by)
        .fetch_optional(pool)
        .await
}

pub async fn list_member_roles(
    pool: &PgPool,
    org_id: &str,
    user_ids: &[String],
) -> Result<Vec<MemberRoleRow>, sqlx::Error> {
    sqlx::query_as::<_, MemberRoleRow>(
        r#"
        SELECT user_id, role FROM org_members
        WHERE org_id = $1 AND user_id = ANY($2::text[])
        "#,
    )
    .bind(org_id)
    .bind(user_ids)
    .fetch_all(pool)
    .await
}

pub async fn list_agent_client_tool_calls(
    pool: &PgPool,
    org_id: &str,
    actor: &str,
) -> Result<Vec<AgentToolCallRow>, sqlx::Error> {
    sqlx::query_as::<_, AgentToolCallRow>(
        r#"
        SELECT target_id, metadata, created_at FROM audit_logs
        WHERE org_id = $1 AND user_id = $2::text AND action = 'mcp.tool.invoked'
        ORDER BY created_at DESC, id DESC
        LIMIT 20
        "#,
    )
    .bind(org_id)
    .bind(actor)
    .fetch_all(pool)
    .await
}

pub async fn list_agent_client_open_requests(
    pool: &PgPool,
    org_id: &str,
    actor: &str,
) -> Result<Vec<AgentOpenRequestRow>, sqlx::Error> {
    sqlx::query_as::<_, AgentOpenRequestRow>(
        r#"
        SELECT id, workflow_id, reasons, created_at, expires_at FROM publish_requests
        WHERE org_id = $1 AND requested_by = $2::text
          AND status = 'pending' AND expires_at > now()
        ORDER BY created_at DESC, id DESC
        LIMIT 20
        "#,
    )
    .bind(org_id)
    .bind(actor)
    .fetch_all(pool)
    .await
}
