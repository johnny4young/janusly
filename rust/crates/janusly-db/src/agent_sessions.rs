use chrono::{DateTime, Utc};
use sqlx::types::Json;
use sqlx::PgPool;

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct AgentSessionRow {
    pub id: String,
    pub agent_client_id: String,
    pub agent_client_name: String,
    pub runtime: String,
    pub project: Option<String>,
    pub model: Option<String>,
    pub status: String,
    pub truncated: bool,
    pub event_count: i32,
    pub started_at: DateTime<Utc>,
    pub last_event_at: DateTime<Utc>,
    pub ended_at: Option<DateTime<Utc>>,
    pub client_created_by: String,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct AgentSessionEventRow {
    pub seq: Option<i64>,
    #[sqlx(rename = "type")]
    pub event_type: String,
    pub agent_id: Option<String>,
    pub parent_agent_id: Option<String>,
    pub agent_type: Option<String>,
    pub tool_use_id: Option<String>,
    pub tool: Option<String>,
    pub tool_kind: Option<String>,
    pub mcp_server: Option<String>,
    pub status: Option<String>,
    pub duration_ms: Option<i64>,
    pub janusly_refs: Option<Json<serde_json::Value>>,
    pub occurred_at: DateTime<Utc>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct PendingAgentGateRow {
    pub id: String,
    pub tool_use_id: String,
    pub tool: String,
    pub mcp_server: Option<String>,
    pub agent_id: Option<String>,
    pub content: Option<Json<serde_json::Value>>,
    pub expires_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct AgentGateDetailRow {
    pub id: String,
    pub org_id: String,
    pub agent_client_id: String,
    pub session_id: String,
    pub tool: String,
    pub content: Option<Json<serde_json::Value>>,
    pub status: String,
    pub client_created_by: String,
    pub agent_client_name: String,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct DecidedAgentGateRow {
    pub id: String,
    pub agent_client_id: String,
    pub session_id: String,
    pub tool: String,
    pub status: String,
}

pub async fn list_agent_sessions(
    pool: &PgPool,
    org_id: &str,
    before_at: DateTime<Utc>,
    before_id: &str,
    limit: i32,
) -> Result<Vec<AgentSessionRow>, sqlx::Error> {
    sqlx::query_as::<_, AgentSessionRow>(
        "SELECT s.id, s.agent_client_id, coalesce(c.name, '')::text AS agent_client_name, \
                s.runtime, s.project, s.model, s.status, s.truncated, s.event_count, \
                s.started_at, s.last_event_at, s.ended_at, \
                coalesce(c.created_by, '')::text AS client_created_by \
         FROM agent_sessions s \
         LEFT JOIN agent_clients c ON c.org_id = s.org_id AND c.id = s.agent_client_id \
         WHERE s.org_id = $1 \
           AND (s.last_event_at, s.id) < ($2, $3) \
         ORDER BY s.last_event_at DESC, s.id DESC \
         LIMIT $4",
    )
    .bind(org_id)
    .bind(before_at)
    .bind(before_id)
    .bind(i64::from(limit))
    .fetch_all(pool)
    .await
}

pub async fn get_agent_session(
    pool: &PgPool,
    org_id: &str,
    session_id: &str,
) -> Result<Option<AgentSessionRow>, sqlx::Error> {
    sqlx::query_as::<_, AgentSessionRow>(
        "SELECT s.id, s.agent_client_id, coalesce(c.name, '')::text AS agent_client_name, \
                s.runtime, s.project, s.model, s.status, s.truncated, s.event_count, \
                s.started_at, s.last_event_at, s.ended_at, \
                coalesce(c.created_by, '')::text AS client_created_by \
         FROM agent_sessions s \
         LEFT JOIN agent_clients c ON c.org_id = s.org_id AND c.id = s.agent_client_id \
         WHERE s.org_id = $1 AND s.id = $2",
    )
    .bind(org_id)
    .bind(session_id)
    .fetch_optional(pool)
    .await
}

pub async fn list_agent_session_events(
    pool: &PgPool,
    org_id: &str,
    session_id: &str,
    row_limit: i64,
) -> Result<Vec<AgentSessionEventRow>, sqlx::Error> {
    sqlx::query_as::<_, AgentSessionEventRow>(
        "SELECT seq, type, agent_id, parent_agent_id, agent_type, tool_use_id, tool, \
                tool_kind, mcp_server, status, duration_ms, janusly_refs, occurred_at \
         FROM agent_session_events \
         WHERE org_id = $1 AND session_id = $2 AND outcome = 'applied' \
         ORDER BY seq \
         LIMIT $3",
    )
    .bind(org_id)
    .bind(session_id)
    .bind(row_limit)
    .fetch_all(pool)
    .await
}

pub async fn verify_agent_session_run_refs(
    pool: &PgPool,
    org_id: &str,
    agent_client_id: &str,
    run_ids: &[String],
) -> Result<Vec<String>, sqlx::Error> {
    if run_ids.is_empty() {
        return Ok(Vec::new());
    }
    sqlx::query_scalar::<_, String>(
        "SELECT r.id FROM runs r \
         JOIN agent_clients starter ON starter.org_id = r.org_id AND 'agent:' || starter.id = r.created_by \
         JOIN agent_clients c ON c.org_id = r.org_id AND c.id = $2 \
         WHERE r.org_id = $1 AND r.id = ANY($3) \
           AND starter.created_by = c.created_by \
         ORDER BY r.id",
    )
    .bind(org_id)
    .bind(agent_client_id)
    .bind(run_ids)
    .fetch_all(pool)
    .await
}

pub async fn list_pending_agent_gates_for_session(
    pool: &PgPool,
    org_id: &str,
    session_id: &str,
    now: DateTime<Utc>,
) -> Result<Vec<PendingAgentGateRow>, sqlx::Error> {
    sqlx::query_as::<_, PendingAgentGateRow>(
        "SELECT id, tool_use_id, tool, mcp_server, agent_id, content, expires_at, created_at \
         FROM agent_session_gates \
         WHERE org_id = $1 AND session_id = $2 AND status = 'pending' \
           AND expires_at > $3 \
         ORDER BY created_at \
         LIMIT 50",
    )
    .bind(org_id)
    .bind(session_id)
    .bind(now)
    .fetch_all(pool)
    .await
}

pub async fn get_agent_gate(
    pool: &PgPool,
    org_id: &str,
    gate_id: &str,
) -> Result<Option<AgentGateDetailRow>, sqlx::Error> {
    sqlx::query_as::<_, AgentGateDetailRow>(
        "SELECT g.id, g.org_id, g.agent_client_id, g.session_id, g.tool, g.content, g.status, \
                c.created_by AS client_created_by, c.name AS agent_client_name \
         FROM agent_session_gates g \
         JOIN agent_clients c ON c.org_id = g.org_id AND c.id = g.agent_client_id \
         WHERE g.org_id = $1 AND g.id = $2",
    )
    .bind(org_id)
    .bind(gate_id)
    .fetch_optional(pool)
    .await
}

pub async fn decide_agent_gate(
    pool: &PgPool,
    org_id: &str,
    gate_id: &str,
    status: &str,
    decided_by: &str,
    decided_at: DateTime<Utc>,
    reason: Option<&str>,
) -> Result<Option<DecidedAgentGateRow>, sqlx::Error> {
    sqlx::query_as::<_, DecidedAgentGateRow>(
        "UPDATE agent_session_gates \
         SET status = $3, decided_by = $4, decided_at = $5, reason = $6 \
         WHERE org_id = $1 AND id = $2 AND status = 'pending' AND expires_at > $5 \
         RETURNING id, agent_client_id, session_id, tool, status",
    )
    .bind(org_id)
    .bind(gate_id)
    .bind(status)
    .bind(decided_by)
    .bind(decided_at)
    .bind(reason)
    .fetch_optional(pool)
    .await
}

pub async fn notify_agent_gate(pool: &PgPool, gate_id: &str) {
    let _ = sqlx::query("SELECT pg_notify('janusly_agent_gates', $1)")
        .bind(gate_id)
        .execute(pool)
        .await;
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct WorkflowDraftRow {
    pub id: String,
    pub org_id: String,
    pub workflow_id: String,
    pub base_version_id: Option<String>,
    pub document: Json<Box<serde_json::value::RawValue>>,
    pub fixtures: Json<Box<serde_json::value::RawValue>>,
    pub digest: String,
    pub created_by: String,
    pub created_at: DateTime<Utc>,
}

pub async fn get_workflow_draft_by_origin(
    pool: &PgPool,
    org_id: &str,
    created_by: &str,
    session_id: &str,
) -> Result<Option<WorkflowDraftRow>, sqlx::Error> {
    sqlx::query_as::<_, WorkflowDraftRow>(
        "SELECT id, org_id, workflow_id, base_version_id, document, fixtures, digest, \
                created_by, created_at \
         FROM workflow_drafts \
         WHERE org_id = $1 AND created_by = $2 \
           AND origin->>'kind' = 'observed_session' \
           AND origin->>'sessionId' = $3::text \
         LIMIT 1",
    )
    .bind(org_id)
    .bind(created_by)
    .bind(session_id)
    .fetch_optional(pool)
    .await
}

pub struct NewSessionWorkflowDraft<'a> {
    pub id: &'a str,
    pub org_id: &'a str,
    pub workflow_id: &'a str,
    pub document: &'a serde_json::Value,
    pub fixtures: &'a serde_json::Value,
    pub digest: &'a str,
    pub created_by: &'a str,
    pub origin: &'a serde_json::Value,
}

pub async fn insert_session_workflow_draft(
    pool: &PgPool,
    p: NewSessionWorkflowDraft<'_>,
) -> Result<Option<WorkflowDraftRow>, sqlx::Error> {
    sqlx::query_as::<_, WorkflowDraftRow>(
        "INSERT INTO workflow_drafts (id, org_id, workflow_id, base_version_id, document, fixtures, digest, created_by, origin) \
         VALUES ($1, $2, $3, NULL, $4, $5, $6, $7, $8) \
         ON CONFLICT (org_id, created_by, (origin->>'sessionId')) \
         WHERE (origin->>'kind' = 'observed_session' AND (origin->>'sessionId') IS NOT NULL) \
         DO NOTHING \
         RETURNING id, org_id, workflow_id, base_version_id, document, fixtures, digest, created_by, created_at",
    )
    .bind(p.id)
    .bind(p.org_id)
    .bind(p.workflow_id)
    .bind(Json(p.document))
    .bind(Json(p.fixtures))
    .bind(p.digest)
    .bind(p.created_by)
    .bind(Json(p.origin))
    .fetch_optional(pool)
    .await
}
