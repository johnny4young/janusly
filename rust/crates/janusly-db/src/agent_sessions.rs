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

/* --------------------- Agent Client Auth & Hook Ingest -------------------- */

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct AgentClientAuthRow {
    pub id: String,
    pub org_id: String,
    pub name: String,
    pub capabilities: Vec<String>,
    pub scope_workflow_ids: Vec<String>,
    pub scope_tags: Vec<String>,
    pub token_digest: Vec<u8>,
    pub rate_limit_per_minute: i32,
    pub created_by: String,
    pub expires_at: DateTime<Utc>,
    pub revoked_at: Option<DateTime<Utc>>,
    pub last_used_at: Option<DateTime<Utc>>,
    pub gate_tools: Vec<String>,
    pub capture_content: bool,
    pub access_expires_at: Option<DateTime<Utc>>,
    pub gate_assignee: Option<String>,
    pub gate_escalate_to: Option<String>,
    pub gate_escalate_after_seconds: Option<i32>,
}

pub async fn get_agent_client_by_token_digest(
    pool: &PgPool,
    digest: &[u8],
) -> Result<Option<AgentClientAuthRow>, sqlx::Error> {
    sqlx::query_as::<_, AgentClientAuthRow>(
        "SELECT id, org_id, name, capabilities, scope_workflow_ids, scope_tags, token_digest, \
                rate_limit_per_minute, created_by, expires_at, revoked_at, last_used_at, \
                gate_tools, capture_content, access_expires_at, \
                gate_assignee, gate_escalate_to, gate_escalate_after_seconds \
         FROM agent_clients \
         WHERE token_digest = $1",
    )
    .bind(digest)
    .fetch_optional(pool)
    .await
}

pub async fn touch_agent_client_last_used(pool: &PgPool, id: &str) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE agent_clients SET last_used_at = now() WHERE id = $1")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct AgentSessionIngestRow {
    pub id: String,
    pub org_id: String,
    pub agent_client_id: String,
    pub external_session_id: String,
    pub runtime: String,
    pub status: String,
    pub truncated: bool,
    pub event_count: i32,
    pub last_seq: i64,
    pub ended_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct AgentSessionReceiptRow {
    pub session_id: String,
    pub outcome: String,
}

pub async fn lock_agent_session_by_external_tx(
    conn: &mut sqlx::PgConnection,
    org_id: &str,
    agent_client_id: &str,
    external_session_id: &str,
) -> Result<Option<AgentSessionIngestRow>, sqlx::Error> {
    sqlx::query_as::<_, AgentSessionIngestRow>(
        "SELECT id, org_id, agent_client_id, external_session_id, runtime, status, \
                truncated, event_count, last_seq, ended_at \
         FROM agent_sessions \
         WHERE org_id = $1 AND agent_client_id = $2 AND external_session_id = $3 \
         FOR UPDATE",
    )
    .bind(org_id)
    .bind(agent_client_id)
    .bind(external_session_id)
    .fetch_optional(conn)
    .await
}

pub async fn lock_agent_client_sessions_tx(
    conn: &mut sqlx::PgConnection,
    agent_client_id: &str,
) -> Result<(), sqlx::Error> {
    let key = format!("agent_sessions:{agent_client_id}");
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(key)
        .execute(conn)
        .await?;
    Ok(())
}

pub async fn count_live_agent_sessions_tx(
    conn: &mut sqlx::PgConnection,
    agent_client_id: &str,
    idle_before: DateTime<Utc>,
) -> Result<i32, sqlx::Error> {
    sqlx::query_scalar::<_, i32>(
        "SELECT count(*)::int FROM agent_sessions \
         WHERE agent_client_id = $1 AND status = 'running' AND last_event_at > $2::timestamptz",
    )
    .bind(agent_client_id)
    .bind(idle_before)
    .fetch_one(conn)
    .await
}

pub async fn insert_agent_session_tx(
    conn: &mut sqlx::PgConnection,
    id: &str,
    org_id: &str,
    agent_client_id: &str,
    external_session_id: &str,
    runtime: &str,
    at: DateTime<Utc>,
) -> Result<Option<AgentSessionIngestRow>, sqlx::Error> {
    sqlx::query_as::<_, AgentSessionIngestRow>(
        "INSERT INTO agent_sessions \
         (id, org_id, agent_client_id, external_session_id, runtime, started_at, last_event_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $6) \
         ON CONFLICT (org_id, agent_client_id, external_session_id) DO NOTHING \
         RETURNING id, org_id, agent_client_id, external_session_id, runtime, status, \
                   truncated, event_count, last_seq, ended_at",
    )
    .bind(id)
    .bind(org_id)
    .bind(agent_client_id)
    .bind(external_session_id)
    .bind(runtime)
    .bind(at)
    .fetch_optional(conn)
    .await
}

pub async fn get_agent_session_receipt_tx(
    conn: &mut sqlx::PgConnection,
    agent_client_id: &str,
    event_id: &str,
) -> Result<Option<AgentSessionReceiptRow>, sqlx::Error> {
    sqlx::query_as::<_, AgentSessionReceiptRow>(
        "SELECT session_id, outcome FROM agent_session_events \
         WHERE agent_client_id = $1 AND event_id = $2",
    )
    .bind(agent_client_id)
    .bind(event_id)
    .fetch_optional(conn)
    .await
}

pub async fn count_agent_session_receipt_tx(
    conn: &mut sqlx::PgConnection,
    org_id: &str,
    id: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE agent_sessions SET event_count = event_count + 1 WHERE org_id = $1 AND id = $2")
        .bind(org_id)
        .bind(id)
        .execute(conn)
        .await?;
    Ok(())
}

pub struct ProjectAgentSessionParams<'a> {
    pub org_id: &'a str,
    pub id: &'a str,
    pub at: DateTime<Utc>,
    pub max_events: i32,
    pub project: Option<&'a str>,
    pub runtime_version: Option<&'a str>,
    pub model: Option<&'a str>,
    pub ends: bool,
    pub end_status: Option<&'a str>,
}

pub async fn project_agent_session_event_tx(
    conn: &mut sqlx::PgConnection,
    p: ProjectAgentSessionParams<'_>,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar::<_, i64>(
        "UPDATE agent_sessions \
         SET event_count = event_count + 1, \
             last_seq = last_seq + 1, \
             last_event_at = GREATEST(last_event_at, $3), \
             project = COALESCE($5, project), \
             runtime_version = COALESCE($6, runtime_version), \
             model = COALESCE($7, model), \
             truncated = truncated OR event_count + 1 >= $4::int, \
             status = CASE WHEN $8::bool THEN 'ended' ELSE status END, \
             end_status = CASE WHEN $8::bool THEN $9 ELSE end_status END, \
             ended_at = CASE WHEN $8::bool THEN COALESCE(ended_at, $3) ELSE ended_at END \
         WHERE org_id = $1 AND id = $2 \
         RETURNING last_seq",
    )
    .bind(p.org_id)
    .bind(p.id)
    .bind(p.at)
    .bind(p.max_events)
    .bind(p.project)
    .bind(p.runtime_version)
    .bind(p.model)
    .bind(p.ends)
    .bind(p.end_status)
    .fetch_one(conn)
    .await
}

pub struct NewAgentSessionEvent<'a> {
    pub id: &'a str,
    pub org_id: &'a str,
    pub agent_client_id: &'a str,
    pub session_id: &'a str,
    pub event_id: &'a str,
    pub seq: Option<i64>,
    pub outcome: &'a str,
    pub event_type: &'a str,
    pub agent_id: Option<&'a str>,
    pub parent_agent_id: Option<&'a str>,
    pub agent_type: Option<&'a str>,
    pub tool_use_id: Option<&'a str>,
    pub tool: Option<&'a str>,
    pub tool_kind: Option<&'a str>,
    pub mcp_server: Option<&'a str>,
    pub status: Option<&'a str>,
    pub duration_ms: Option<i64>,
    pub janusly_refs: Option<&'a serde_json::Value>,
    pub occurred_at: DateTime<Utc>,
    pub received_at: DateTime<Utc>,
}

pub async fn insert_agent_session_event_tx(
    conn: &mut sqlx::PgConnection,
    p: NewAgentSessionEvent<'_>,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        "INSERT INTO agent_session_events ( \
           id, org_id, agent_client_id, session_id, event_id, seq, outcome, type, \
           agent_id, parent_agent_id, agent_type, tool_use_id, tool, tool_kind, mcp_server, \
           status, duration_ms, janusly_refs, occurred_at, received_at \
         ) VALUES ( \
           $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, $20 \
         ) \
         ON CONFLICT (agent_client_id, event_id) DO NOTHING",
    )
    .bind(p.id)
    .bind(p.org_id)
    .bind(p.agent_client_id)
    .bind(p.session_id)
    .bind(p.event_id)
    .bind(p.seq)
    .bind(p.outcome)
    .bind(p.event_type)
    .bind(p.agent_id)
    .bind(p.parent_agent_id)
    .bind(p.agent_type)
    .bind(p.tool_use_id)
    .bind(p.tool)
    .bind(p.tool_kind)
    .bind(p.mcp_server)
    .bind(p.status)
    .bind(p.duration_ms)
    .bind(p.janusly_refs.map(Json))
    .bind(p.occurred_at)
    .bind(p.received_at)
    .execute(conn)
    .await?;
    Ok(res.rows_affected())
}

/* --------------------- Agent Session Gates (Open / Poll / Escalate) ------- */

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct AgentGateRow {
    pub id: String,
    pub org_id: String,
    pub agent_client_id: String,
    pub session_id: String,
    pub tool_use_id: String,
    pub tool: String,
    pub mcp_server: Option<String>,
    pub agent_id: Option<String>,
    pub status: String,
    pub reason: Option<String>,
    pub expires_at: DateTime<Utc>,
    pub decided_at: Option<DateTime<Utc>>,
    pub assignee: Option<String>,
    pub escalate_to: Option<String>,
    pub escalate_at: Option<DateTime<Utc>>,
    pub escalated_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct AgentGateClientRow {
    pub id: String,
    pub status: String,
    pub reason: Option<String>,
    pub expires_at: DateTime<Utc>,
    pub decided_at: Option<DateTime<Utc>>,
    pub tool: String,
    pub session_id: String,
    pub assignee: Option<String>,
    pub escalate_to: Option<String>,
    pub escalate_at: Option<DateTime<Utc>>,
    pub escalated_at: Option<DateTime<Utc>>,
    pub external_session_id: String,
}

pub async fn get_agent_session_by_external_tx(
    conn: &mut sqlx::PgConnection,
    org_id: &str,
    agent_client_id: &str,
    external_session_id: &str,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar::<_, String>(
        "SELECT id FROM agent_sessions \
         WHERE org_id = $1 AND agent_client_id = $2 AND external_session_id = $3",
    )
    .bind(org_id)
    .bind(agent_client_id)
    .bind(external_session_id)
    .fetch_optional(conn)
    .await
}

pub async fn get_agent_gate_by_call_tx(
    conn: &mut sqlx::PgConnection,
    session_id: &str,
    tool_use_id: &str,
) -> Result<Option<AgentGateRow>, sqlx::Error> {
    sqlx::query_as::<_, AgentGateRow>(
        "SELECT id, org_id, agent_client_id, session_id, tool_use_id, tool, mcp_server, \
                agent_id, status, reason, expires_at, decided_at, assignee, escalate_to, \
                escalate_at, escalated_at \
         FROM agent_session_gates \
         WHERE session_id = $1 AND tool_use_id = $2",
    )
    .bind(session_id)
    .bind(tool_use_id)
    .fetch_optional(conn)
    .await
}

pub async fn expire_agent_gates_for_client_tx(
    conn: &mut sqlx::PgConnection,
    agent_client_id: &str,
    now: DateTime<Utc>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE agent_session_gates SET status = 'expired' \
         WHERE agent_client_id = $1 AND status = 'pending' AND expires_at <= $2",
    )
    .bind(agent_client_id)
    .bind(now)
    .execute(conn)
    .await?;
    Ok(())
}

pub async fn count_pending_agent_gates_tx(
    conn: &mut sqlx::PgConnection,
    agent_client_id: &str,
) -> Result<i32, sqlx::Error> {
    sqlx::query_scalar::<_, i32>(
        "SELECT count(*)::int FROM agent_session_gates \
         WHERE agent_client_id = $1 AND status = 'pending'",
    )
    .bind(agent_client_id)
    .fetch_one(conn)
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn insert_agent_gate_tx(
    conn: &mut sqlx::PgConnection,
    id: &str,
    org_id: &str,
    agent_client_id: &str,
    session_id: &str,
    tool_use_id: &str,
    tool: &str,
    mcp_server: Option<&str>,
    agent_id: Option<&str>,
    content: Option<&str>,
    expires_at: DateTime<Utc>,
    assignee: Option<&str>,
    escalate_to: Option<&str>,
    escalate_at: Option<DateTime<Utc>>,
) -> Result<Option<AgentGateRow>, sqlx::Error> {
    sqlx::query_as::<_, AgentGateRow>(
        "INSERT INTO agent_session_gates ( \
           id, org_id, agent_client_id, session_id, tool_use_id, tool, mcp_server, \
           agent_id, content, expires_at, assignee, escalate_to, escalate_at \
         ) VALUES ( \
           $1, $2, $3, $4, $5, $6, $7, $8, $9::jsonb, $10, $11, $12, $13 \
         ) \
         ON CONFLICT (session_id, tool_use_id) DO NOTHING \
         RETURNING id, org_id, agent_client_id, session_id, tool_use_id, tool, mcp_server, \
                   agent_id, status, reason, expires_at, decided_at, assignee, escalate_to, \
                   escalate_at, escalated_at",
    )
    .bind(id)
    .bind(org_id)
    .bind(agent_client_id)
    .bind(session_id)
    .bind(tool_use_id)
    .bind(tool)
    .bind(mcp_server)
    .bind(agent_id)
    .bind(content)
    .bind(expires_at)
    .bind(assignee)
    .bind(escalate_to)
    .bind(escalate_at)
    .fetch_optional(conn)
    .await
}

pub async fn get_agent_gate_for_client(
    pool: &PgPool,
    org_id: &str,
    agent_client_id: &str,
    id: &str,
) -> Result<Option<AgentGateClientRow>, sqlx::Error> {
    sqlx::query_as::<_, AgentGateClientRow>(
        "SELECT g.id, g.status, g.reason, g.expires_at, g.decided_at, g.tool, g.session_id, \
                g.assignee, g.escalate_to, g.escalate_at, g.escalated_at, s.external_session_id \
         FROM agent_session_gates g \
         JOIN agent_sessions s ON s.id = g.session_id \
         WHERE g.org_id = $1 AND g.agent_client_id = $2 AND g.id = $3",
    )
    .bind(org_id)
    .bind(agent_client_id)
    .bind(id)
    .fetch_optional(pool)
    .await
}

pub async fn expire_agent_gate(
    pool: &PgPool,
    org_id: &str,
    agent_client_id: &str,
    id: &str,
    now: DateTime<Utc>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE agent_session_gates SET status = 'expired' \
         WHERE org_id = $1 AND agent_client_id = $2 AND id = $3 \
           AND status = 'pending' AND expires_at <= $4",
    )
    .bind(org_id)
    .bind(agent_client_id)
    .bind(id)
    .bind(now)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn escalate_agent_gate_tx(
    conn: &mut sqlx::PgConnection,
    org_id: &str,
    agent_client_id: &str,
    id: &str,
    now: DateTime<Utc>,
) -> Result<Option<AgentGateRow>, sqlx::Error> {
    sqlx::query_as::<_, AgentGateRow>(
        "UPDATE agent_session_gates SET assignee = escalate_to, escalated_at = $4 \
         WHERE org_id = $1 AND agent_client_id = $2 AND id = $3 \
           AND status = 'pending' AND expires_at > $4 \
           AND escalated_at IS NULL AND escalate_at <= $4 \
         RETURNING id, org_id, agent_client_id, session_id, tool_use_id, tool, mcp_server, \
                   agent_id, status, reason, expires_at, decided_at, assignee, escalate_to, \
                   escalate_at, escalated_at",
    )
    .bind(org_id)
    .bind(agent_client_id)
    .bind(id)
    .bind(now)
    .fetch_optional(conn)
    .await
}
