use chrono::{DateTime, Utc};
use serde_json::value::RawValue;
use sqlx::types::Json;
use sqlx::{FromRow, PgPool};

#[derive(Debug, Clone, FromRow)]
pub struct RunMapNodeRow {
    pub node_id: String,
    pub status: String,
    pub attempts: i32,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
    pub state_json: Option<Json<Box<RawValue>>>,
    pub failed_child_run_id: String,
}

#[derive(Debug, Clone, FromRow)]
pub struct RunNodeCostRow {
    pub node_id: String,
    pub cost_usd: f64,
    pub tokens: i64,
}

#[derive(Debug, Clone, FromRow)]
pub struct RunWorkflowForOrgRow {
    pub workflow_id: String,
    pub created_by: String,
}

#[derive(Debug, Clone, FromRow)]
pub struct RunNodeTypicalDurationRow {
    pub node_id: String,
    pub median_ms: f64,
}

#[derive(Debug, Clone, FromRow)]
pub struct RunAgentEventRow {
    pub node_id: String,
    pub event_type: String,
    pub payload: Option<Json<Box<RawValue>>>,
    pub created_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct PendingToolApprovalRequesterRow {
    pub node_id: String,
    pub requester_ids: Vec<String>,
    pub eligible_approvers: Option<i32>,
}

#[derive(Debug, Clone, FromRow)]
pub struct RunWriteAttemptRow {
    pub node_id: String,
    pub attempts: i32,
}

#[derive(Debug, Clone, FromRow)]
pub struct AgentSessionForRunRow {
    pub id: String,
    pub agent_client_name: String,
    pub runtime: String,
}

#[derive(Debug, Clone, FromRow)]
pub struct RunOriginRow {
    pub started_by: String,
    pub trigger_kind: String,
    pub version: i32,
    pub version_saved_by: String,
}

#[derive(Debug, Clone, FromRow)]
pub struct RunActivityRow {
    pub id: String,
    pub user_id: String,
    pub action: String,
    pub target_id: String,
    pub metadata: Option<Json<Box<RawValue>>>,
    pub created_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct PendingToolApprovalRow {
    pub id: String,
    pub run_id: String,
    pub node_id: String,
    pub tool: String,
    pub requester_ids: Vec<String>,
    pub expires_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
    pub workflow_id: String,
    pub started_by: String,
    pub service_principal: String,
    pub workflow_name: String,
    pub step_label: String,
}

#[derive(Debug, Clone, FromRow)]
pub struct WaitingPersonStepRow {
    pub run_id: String,
    pub node_id: String,
    pub started_at: Option<DateTime<Utc>>,
    pub kind: String,
    pub workflow_id: String,
    pub started_by: String,
    pub service_principal: String,
    pub workflow_name: String,
    pub waiting_title: String,
    pub step_label: String,
    pub deadline_at: String,
    pub on_timeout: String,
}

#[derive(Debug, Clone, FromRow)]
pub struct PublishRequestNameRow {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, FromRow)]
pub struct PendingAgentGateRow {
    pub id: String,
    pub session_id: String,
    pub tool: String,
    pub expires_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
    pub assignee: Option<String>,
    pub agent_client_id: String,
    pub client_created_by: String,
    pub agent_client_name: String,
}

#[derive(Debug, Clone, FromRow)]
pub struct RecoveryPatchAwaitingApprovalRow {
    pub id: String,
    pub run_id: String,
    pub source_node_id: String,
    pub workflow_id: String,
    pub updated_at: DateTime<Utc>,
    pub workflow_name: String,
    pub step_label: String,
    pub candidate_actor_kind: String,
    pub candidate_actor_id: String,
    pub validation_actor_id: String,
}

#[derive(Debug, Clone, FromRow)]
pub struct OpenHandoffRow {
    pub id: String,
    pub kind: String,
    pub from_actor: String,
    pub requested_by: String,
    pub question: String,
    pub workflow_id: Option<String>,
    pub draft_name: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct DecisionsSinceRow {
    pub by_you: i32,
    pub by_others: i32,
}

#[derive(Debug, Clone, FromRow)]
pub struct ToolApprovalDecisionRow {
    pub id: String,
    pub run_id: String,
    pub node_id: String,
    pub tool: String,
    pub params_json: Option<Json<Box<RawValue>>>,
    pub params_digest: String,
    pub requester_ids: Vec<String>,
    pub status: String,
    pub decided_by: Option<String>,
    pub decided_at: Option<DateTime<Utc>>,
    pub consumed_at: Option<DateTime<Utc>>,
    pub expires_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
    pub run_status: String,
    pub replay: bool,
    pub workflow_id: String,
    pub started_by: String,
    pub service_principal: String,
    pub version_saved_by: String,
    pub workflow_name: String,
    pub step_label: String,
    pub workflow: Option<Json<Box<RawValue>>>,
    pub waiting: bool,
}

#[derive(Debug, Clone, FromRow)]
pub struct EarlierToolDecisionRow {
    pub run_id: String,
    pub status: String,
    pub decided_by: String,
    pub decided_at: DateTime<Utc>,
    pub approved: i32,
    pub denied: i32,
}

#[derive(Debug, Clone, FromRow)]
pub struct PriorStepRow {
    pub node_id: String,
    pub status: String,
    pub finished_at: Option<DateTime<Utc>>,
    pub total: i32,
}

#[derive(Debug, Clone, FromRow)]
pub struct MemberEmailRow {
    pub user_id: String,
    pub email: String,
}

#[derive(Debug, Clone, FromRow)]
pub struct AgentClientCreatorRow {
    pub id: String,
    pub created_by: String,
}

#[derive(Debug, Clone, FromRow)]
pub struct AgentClientNameRow {
    pub id: String,
    pub name: String,
}

pub async fn list_run_map_nodes(
    pool: &PgPool,
    org_id: &str,
    run_id: &str,
) -> Result<Vec<RunMapNodeRow>, sqlx::Error> {
    sqlx::query_as::<_, RunMapNodeRow>(
        r#"
        SELECT node_id, status, coalesce(attempts, 0)::int AS attempts, started_at, finished_at, state_json,
               coalesce(error_json->>'childRunId', '')::text AS failed_child_run_id
        FROM run_nodes
        WHERE org_id = $1 AND run_id = $2
        ORDER BY node_id
        "#,
    )
    .bind(org_id)
    .bind(run_id)
    .fetch_all(pool)
    .await
}

pub async fn list_run_node_costs(
    pool: &PgPool,
    org_id: &str,
    run_id: &str,
) -> Result<Vec<RunNodeCostRow>, sqlx::Error> {
    sqlx::query_as::<_, RunNodeCostRow>(
        r#"
        SELECT coalesce(metadata->>'nodeId', '')::text AS node_id,
               coalesce(sum(greatest((metadata->>'costUsd')::double precision, 0))
                 FILTER (WHERE jsonb_typeof(metadata->'costUsd') = 'number'), 0)::float8 AS cost_usd,
               coalesce(sum(quantity), 0)::bigint AS tokens
        FROM usage_events
        WHERE org_id = $1 AND run_id = $2 AND metric = 'llm.completion'
          AND metadata->'providerSimulated' IS DISTINCT FROM 'true'::jsonb
        GROUP BY 1
        "#,
    )
    .bind(org_id)
    .bind(run_id)
    .fetch_all(pool)
    .await
}

pub async fn get_run_workflow_for_org(
    pool: &PgPool,
    org_id: &str,
    run_id: &str,
) -> Result<Option<RunWorkflowForOrgRow>, sqlx::Error> {
    sqlx::query_as::<_, RunWorkflowForOrgRow>(
        r#"
        SELECT coalesce(workflow_id, '')::text AS workflow_id,
               coalesce(created_by, '')::text AS created_by
        FROM runs
        WHERE org_id = $1 AND id = $2
        "#,
    )
    .bind(org_id)
    .bind(run_id)
    .fetch_optional(pool)
    .await
}

pub async fn list_run_node_typical_durations(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
    run_id: &str,
    node_ids: &[String],
) -> Result<Vec<RunNodeTypicalDurationRow>, sqlx::Error> {
    sqlx::query_as::<_, RunNodeTypicalDurationRow>(
        r#"
        WITH recent_runs AS (
          SELECT r.id FROM runs r
          WHERE r.org_id = $1 AND r.workflow_id = $2::text AND r.id <> $3
          ORDER BY r.created_at DESC, r.id DESC
          LIMIT 200
        )
        SELECT rn.node_id,
               (percentile_cont(0.5) WITHIN GROUP (ORDER BY extract(epoch FROM rn.finished_at - rn.started_at) * 1000))::float8 AS median_ms
        FROM recent_runs
        JOIN run_nodes rn ON rn.org_id = $1 AND rn.run_id = recent_runs.id
        WHERE rn.status = 'succeeded' AND rn.started_at IS NOT NULL AND rn.finished_at IS NOT NULL
          AND rn.node_id = ANY($4::text[])
        GROUP BY rn.node_id
        "#,
    )
    .bind(org_id)
    .bind(workflow_id)
    .bind(run_id)
    .bind(node_ids)
    .fetch_all(pool)
    .await
}

pub async fn list_run_agent_events(
    pool: &PgPool,
    org_id: &str,
    run_id: &str,
    per_node: i32,
) -> Result<Vec<RunAgentEventRow>, sqlx::Error> {
    sqlx::query_as::<_, RunAgentEventRow>(
        r#"
        SELECT node_id, type AS event_type, payload, created_at FROM (
          SELECT coalesce(node_id, '')::text AS node_id, type, payload, created_at, seq,
                 row_number() OVER (PARTITION BY node_id ORDER BY seq DESC) AS recent
          FROM run_events
          WHERE org_id = $1 AND run_id = $2 AND (type LIKE 'agent.%' OR type LIKE 'multi_agent.%')
        ) events
        WHERE recent <= $3::int
        ORDER BY seq
        "#,
    )
    .bind(org_id)
    .bind(run_id)
    .bind(per_node)
    .fetch_all(pool)
    .await
}

pub async fn list_pending_tool_approval_requesters(
    pool: &PgPool,
    org_id: &str,
    run_id: &str,
) -> Result<Vec<PendingToolApprovalRequesterRow>, sqlx::Error> {
    sqlx::query_as::<_, PendingToolApprovalRequesterRow>(
        r#"
        SELECT node_id, requester_ids, eligible_approvers
        FROM tool_approval_requests
        WHERE org_id = $1 AND run_id = $2 AND status = 'pending' AND consumed_at IS NULL AND expires_at > now()
        "#,
    )
    .bind(org_id)
    .bind(run_id)
    .fetch_all(pool)
    .await
}

pub async fn list_run_write_attempts(
    pool: &PgPool,
    org_id: &str,
    run_id: &str,
) -> Result<Vec<RunWriteAttemptRow>, sqlx::Error> {
    sqlx::query_as::<_, RunWriteAttemptRow>(
        r#"
        SELECT node_id, count(*)::int AS attempts FROM (
          SELECT coalesce(e.node_id, '')::text AS node_id, e.type, e.seq,
                 max(e.seq) FILTER (WHERE e.type = 'node.running') OVER (PARTITION BY e.node_id) AS claimed
          FROM run_events e
          WHERE e.org_id = $1 AND e.run_id = $2
            AND (e.type = 'node.running' OR e.type LIKE '%.write.attempted')
        ) marks
        WHERE type LIKE '%.write.attempted' AND seq > coalesce(claimed, 0)
        GROUP BY node_id
        "#,
    )
    .bind(org_id)
    .bind(run_id)
    .fetch_all(pool)
    .await
}

pub async fn list_agent_sessions_for_run(
    pool: &PgPool,
    org_id: &str,
    run_id: &str,
) -> Result<Vec<AgentSessionForRunRow>, sqlx::Error> {
    sqlx::query_as::<_, AgentSessionForRunRow>(
        r#"
        SELECT DISTINCT s.id, c.name AS agent_client_name, s.runtime, s.last_event_at
        FROM agent_session_events e
        JOIN agent_sessions s ON s.id = e.session_id AND s.org_id = e.org_id
        JOIN agent_clients c ON c.org_id = s.org_id AND c.id = s.agent_client_id
        JOIN runs r ON r.org_id = e.org_id AND r.id = $2::text
        JOIN agent_clients starter ON starter.org_id = r.org_id AND 'agent:' || starter.id = r.created_by
        WHERE e.org_id = $1 AND e.janusly_refs->>'runId' = $2::text
          AND starter.created_by = c.created_by
        ORDER BY s.last_event_at DESC
        LIMIT 10
        "#,
    )
    .bind(org_id)
    .bind(run_id)
    .fetch_all(pool)
    .await
}

pub async fn get_run_origin(
    pool: &PgPool,
    org_id: &str,
    run_id: &str,
) -> Result<Option<RunOriginRow>, sqlx::Error> {
    sqlx::query_as::<_, RunOriginRow>(
        r#"
        SELECT
          coalesce((SELECT CASE WHEN first.type = 'run.started' THEN first.actor END
                    FROM (SELECT e.type, e.actor FROM run_events e WHERE e.run_id = r.id AND e.org_id = r.org_id ORDER BY e.seq LIMIT 1) first),
                   (SELECT sa.actor FROM run_actors sa WHERE sa.run_id = r.id AND sa.node_id = '' AND sa.role = 'service' LIMIT 1),
                   r.created_by, '')::text AS started_by,
          coalesce(r.trigger_kind, '')::text AS trigger_kind,
          coalesce(v.version, 0)::int AS version,
          coalesce(v.created_by, '')::text AS version_saved_by
        FROM runs r
        LEFT JOIN workflow_versions v ON v.org_id = r.org_id AND v.id = r.workflow_version_id
        WHERE r.org_id = $1 AND r.id = $2
        "#,
    )
    .bind(org_id)
    .bind(run_id)
    .fetch_optional(pool)
    .await
}

pub async fn list_run_activity(
    pool: &PgPool,
    include_mcp: bool,
    org_id: &str,
    run_id: &str,
    page_limit: i32,
) -> Result<Vec<RunActivityRow>, sqlx::Error> {
    sqlx::query_as::<_, RunActivityRow>(
        r#"
        SELECT id, user_id, action, target_id, metadata, created_at FROM (
          (SELECT a.id, coalesce(a.user_id, '')::text AS user_id, a.action, coalesce(a.target_id, '')::text AS target_id, a.metadata, a.created_at
           FROM audit_logs a
           WHERE $1::bool AND a.org_id = $2 AND a.action = 'mcp.tool.invoked'
             AND (a.metadata #>> '{subject,runId}') = $3::text
           ORDER BY a.created_at DESC, a.id DESC
           LIMIT $4)
          UNION ALL
          (SELECT a.id, coalesce(a.user_id, '')::text AS user_id, a.action, coalesce(a.target_id, '')::text AS target_id, a.metadata, a.created_at
           FROM audit_logs a
           WHERE a.org_id = $2 AND a.target_id = $3::text AND a.action = 'ai.run.explained'
           ORDER BY a.created_at DESC, a.id DESC
           LIMIT $4)
        ) activity
        ORDER BY created_at DESC, id DESC
        LIMIT $4
        "#,
    )
    .bind(include_mcp)
    .bind(org_id)
    .bind(run_id)
    .bind(page_limit)
    .fetch_all(pool)
    .await
}

pub async fn list_pending_tool_approvals_for_org(
    pool: &PgPool,
    org_id: &str,
    exclude_viewer: Option<&str>,
) -> Result<Vec<PendingToolApprovalRow>, sqlx::Error> {
    sqlx::query_as::<_, PendingToolApprovalRow>(
        r#"
        SELECT t.id, t.run_id, t.node_id, t.tool, t.requester_ids, t.expires_at, t.created_at,
               coalesce(r.workflow_id, '')::text AS workflow_id, coalesce(r.created_by, '')::text AS started_by,
               coalesce((SELECT sa.actor FROM run_actors sa WHERE sa.run_id = r.id AND sa.node_id = '' AND sa.role = 'service' LIMIT 1), '')::text AS service_principal,
               coalesce(w.name, r.input_json->'workflow'->>'name', '')::text AS workflow_name,
               coalesce(jsonb_path_query_first(r.input_json, '$.workflow.nodes[*] ? (@.id == $node).label', jsonb_build_object('node', t.node_id)) #>> '{}', '')::text AS step_label
        FROM tool_approval_requests t
        JOIN runs r ON r.id = t.run_id AND r.org_id = t.org_id
        LEFT JOIN workflows w ON w.org_id = r.org_id AND w.id = r.workflow_id
        WHERE t.org_id = $1 AND t.status = 'pending' AND t.consumed_at IS NULL AND t.expires_at > now()
          AND ($2::text IS NULL OR $2::text <> ALL (t.requester_ids))
          AND r.status = 'running' AND r.replay_mode IS NULL
          AND EXISTS (SELECT 1 FROM run_nodes rn WHERE rn.org_id = t.org_id AND rn.run_id = t.run_id AND rn.node_id = t.node_id
                      AND rn.status = 'waiting' AND rn.state_json #>> '{waiting,kind}' = 'tool_approval')
        ORDER BY t.created_at
        LIMIT 50
        "#,
    )
    .bind(org_id)
    .bind(exclude_viewer)
    .fetch_all(pool)
    .await
}

pub async fn list_waiting_person_steps_for_org(
    pool: &PgPool,
    org_id: &str,
) -> Result<Vec<WaitingPersonStepRow>, sqlx::Error> {
    sqlx::query_as::<_, WaitingPersonStepRow>(
        r#"
        SELECT rn.run_id, rn.node_id, rn.started_at, coalesce(rn.state_json->'waiting'->>'kind', '')::text AS kind,
               coalesce(r.workflow_id, '')::text AS workflow_id, coalesce(r.created_by, '')::text AS started_by,
               coalesce((SELECT sa.actor FROM run_actors sa WHERE sa.run_id = r.id AND sa.node_id = '' AND sa.role = 'service' LIMIT 1), '')::text AS service_principal,
               coalesce(w.name, r.input_json->'workflow'->>'name', '')::text AS workflow_name,
               coalesce(rn.state_json->'waiting'->>'title', '')::text AS waiting_title,
               coalesce(jsonb_path_query_first(r.input_json, '$.workflow.nodes[*] ? (@.id == $node).label', jsonb_build_object('node', rn.node_id)) #>> '{}', '')::text AS step_label,
               coalesce(CASE WHEN rn.state_json->'waiting'->>'kind' = 'human_form' THEN rn.state_json->'waiting'->>'resumeTokenExpiresAt'
                             WHEN rn.state_json->'waiting'->'timeoutState' IS NULL OR rn.state_json->'waiting'->'timeoutState' = 'null'::jsonb
                             THEN rn.state_json->'waiting'->>'deadlineAt' END, '')::text AS deadline_at,
               coalesce(rn.state_json->'waiting'->>'onTimeout', '')::text AS on_timeout
        FROM run_nodes rn
        JOIN runs r ON r.org_id = rn.org_id AND r.id = rn.run_id
        LEFT JOIN workflows w ON w.org_id = r.org_id AND w.id = r.workflow_id
        WHERE rn.org_id = $1 AND rn.status = 'waiting' AND r.status = 'running' AND r.replay_mode IS NULL
          AND (rn.state_json->'waiting'->>'kind' = 'approval'
               OR (rn.state_json->'waiting'->>'kind' = 'human_form'
                   AND (rn.state_json->'waiting'->>'resumeTokenExpiresAt')::timestamptz > now()))
        ORDER BY nullif(CASE WHEN rn.state_json->'waiting'->>'kind' = 'human_form' THEN rn.state_json->'waiting'->>'resumeTokenExpiresAt'
                             WHEN rn.state_json->'waiting'->'timeoutState' IS NULL OR rn.state_json->'waiting'->'timeoutState' = 'null'::jsonb
                             THEN rn.state_json->'waiting'->>'deadlineAt' END, '') NULLS LAST,
                 rn.started_at NULLS LAST
        LIMIT 50
        "#,
    )
    .bind(org_id)
    .fetch_all(pool)
    .await
}

pub async fn list_publish_request_names(
    pool: &PgPool,
    org_id: &str,
    ids: &[String],
) -> Result<Vec<PublishRequestNameRow>, sqlx::Error> {
    sqlx::query_as::<_, PublishRequestNameRow>(
        r#"
        SELECT pr.id, coalesce(w.name, d.document->>'name', '')::text AS name
        FROM publish_requests pr
        LEFT JOIN workflows w ON w.org_id = pr.org_id AND w.id = pr.workflow_id
        LEFT JOIN workflow_drafts d ON w.id IS NULL AND d.org_id = pr.org_id AND d.id = pr.draft_id
        WHERE pr.org_id = $1 AND pr.id = ANY($2::text[])
        "#,
    )
    .bind(org_id)
    .bind(ids)
    .fetch_all(pool)
    .await
}

pub async fn list_pending_agent_gates_for_org(
    pool: &PgPool,
    org_id: &str,
    now: DateTime<Utc>,
    exclude_creator: Option<&str>,
) -> Result<Vec<PendingAgentGateRow>, sqlx::Error> {
    sqlx::query_as::<_, PendingAgentGateRow>(
        r#"
        SELECT g.id, g.session_id, g.tool, g.expires_at, g.created_at, g.assignee,
               c.id AS agent_client_id, c.created_by AS client_created_by, c.name AS agent_client_name
        FROM agent_session_gates g
        JOIN agent_clients c ON c.org_id = g.org_id AND c.id = g.agent_client_id
        WHERE g.org_id = $1 AND g.status = 'pending' AND g.expires_at > $2::timestamptz
          AND ($3::text IS NULL OR c.created_by <> $3::text)
        ORDER BY g.created_at
        LIMIT 50
        "#,
    )
    .bind(org_id)
    .bind(now)
    .bind(exclude_creator)
    .fetch_all(pool)
    .await
}

pub async fn list_recovery_patches_awaiting_approval(
    pool: &PgPool,
    org_id: &str,
) -> Result<Vec<RecoveryPatchAwaitingApprovalRow>, sqlx::Error> {
    sqlx::query_as::<_, RecoveryPatchAwaitingApprovalRow>(
        r#"
        SELECT c.id, c.run_id, c.source_node_id, coalesce(c.workflow_id, '')::text AS workflow_id, c.updated_at,
               coalesce(w.name, r.input_json->'workflow'->>'name', '')::text AS workflow_name,
               coalesce(jsonb_path_query_first(r.input_json, '$.workflow.nodes[*] ? (@.id == $node).label', jsonb_build_object('node', c.source_node_id)) #>> '{}', '')::text AS step_label,
               coalesce(cand.actor_kind, 'system')::text AS candidate_actor_kind,
               coalesce(cand.actor_id, '')::text AS candidate_actor_id,
               coalesce(val.actor_id, '')::text AS validation_actor_id
        FROM recovery_cases c
        LEFT JOIN runs r ON r.org_id = c.org_id AND r.id = c.run_id
        LEFT JOIN workflows w ON w.org_id = c.org_id AND w.id = c.workflow_id
        LEFT JOIN LATERAL (
          SELECT a.actor_id, a.payload_json FROM recovery_case_artifacts a
          WHERE a.org_id = c.org_id AND a.case_id = c.id AND a.kind = 'validation'
          ORDER BY a.created_at DESC, a.id DESC LIMIT 1
        ) val ON true
        LEFT JOIN recovery_case_artifacts cand ON cand.org_id = c.org_id AND cand.case_id = c.id
          AND cand.kind = 'candidate' AND cand.id = val.payload_json->>'candidateArtifactId'
        WHERE c.org_id = $1 AND c.state = 'awaiting_approval' AND c.source = 'semantic_violation'
          AND NOT EXISTS (
            SELECT 1 FROM recovery_approval_grants g
            WHERE g.org_id = c.org_id AND g.case_id = c.id AND g.case_revision = c.revision
              AND g.consumed_at IS NULL AND g.revoked_at IS NULL AND g.expires_at > now()
          )
        ORDER BY c.updated_at, c.id
        LIMIT 50
        "#,
    )
    .bind(org_id)
    .fetch_all(pool)
    .await
}

pub async fn list_open_handoffs_for_org(
    pool: &PgPool,
    org_id: &str,
) -> Result<Vec<OpenHandoffRow>, sqlx::Error> {
    sqlx::query_as::<_, OpenHandoffRow>(
        r#"
        SELECT id, kind, from_actor, requested_by, question, workflow_id, draft_name, created_at
        FROM handoffs
        WHERE org_id = $1 AND status = 'open'
        ORDER BY created_at, id
        LIMIT 200
        "#,
    )
    .bind(org_id)
    .fetch_all(pool)
    .await
}

pub async fn count_decisions_since(
    pool: &PgPool,
    org_id: &str,
    viewer: &str,
    since: DateTime<Utc>,
) -> Result<DecisionsSinceRow, sqlx::Error> {
    sqlx::query_as::<_, DecisionsSinceRow>(
        r#"
        WITH decided AS (
          SELECT t.decided_by AS actor FROM tool_approval_requests t
          WHERE t.org_id = $1 AND t.decided_at >= $3::timestamptz AND t.decided_by IS NOT NULL
          UNION ALL
          SELECT p.decided_by FROM publish_requests p
          WHERE p.org_id = $1 AND p.decided_at >= $3::timestamptz AND p.decided_by IS NOT NULL
          UNION ALL
          SELECT g.decided_by FROM agent_session_gates g
          WHERE g.org_id = $1 AND g.decided_at >= $3::timestamptz AND g.decided_by IS NOT NULL
          UNION ALL
          SELECT h.answered_by FROM handoffs h
          WHERE h.org_id = $1 AND h.answered_at >= $3::timestamptz AND h.answered_by IS NOT NULL
          UNION ALL
          SELECT rg.granted_by FROM (
            SELECT DISTINCT ra.case_id, ra.case_revision, ra.granted_by FROM recovery_approval_grants ra
            WHERE ra.org_id = $1 AND ra.created_at >= $3::timestamptz
          ) rg
          UNION ALL
          SELECT a.user_id FROM audit_logs a JOIN runs r ON r.org_id = a.org_id AND r.id = a.target_id
          WHERE a.org_id = $1 AND a.action = 'run.resumed' AND a.created_at >= $3::timestamptz
            AND a.user_id IS NOT NULL
            AND (a.user_id = $2::text
                 OR EXISTS (SELECT 1 FROM org_members m WHERE m.org_id = a.org_id AND m.user_id = a.user_id))
            AND jsonb_path_exists(r.input_json, '$.workflow.nodes[*] ? (@.id == $node && (@.type == "approval" || @.type == "human_form"))',
                                  jsonb_build_object('node', a.metadata->>'nodeId'))
        )
        SELECT count(*) FILTER (WHERE d.actor = $2::text)::int AS by_you,
               count(*) FILTER (WHERE d.actor <> $2::text)::int AS by_others
        FROM decided d
        "#,
    )
    .bind(org_id)
    .bind(viewer)
    .bind(since)
    .fetch_one(pool)
    .await
}

pub async fn get_tool_approval_decision(
    pool: &PgPool,
    org_id: &str,
    id: &str,
) -> Result<Option<ToolApprovalDecisionRow>, sqlx::Error> {
    sqlx::query_as::<_, ToolApprovalDecisionRow>(
        r#"
        SELECT t.id, t.run_id, t.node_id, t.tool, t.params_json, t.params_digest, t.requester_ids, t.status,
               t.decided_by, t.decided_at, t.consumed_at, t.expires_at, t.created_at,
               r.status AS run_status, (r.replay_mode IS NOT NULL)::bool AS replay,
               coalesce(r.workflow_id, '')::text AS workflow_id, coalesce(r.created_by, '')::text AS started_by,
               coalesce((SELECT sa.actor FROM run_actors sa WHERE sa.run_id = r.id AND sa.node_id = '' AND sa.role = 'service' LIMIT 1), '')::text AS service_principal,
               coalesce(v.created_by, '')::text AS version_saved_by,
               coalesce(w.name, r.input_json->'workflow'->>'name', '')::text AS workflow_name,
               coalesce(jsonb_path_query_first(r.input_json, '$.workflow.nodes[*] ? (@.id == $node).label', jsonb_build_object('node', t.node_id)) #>> '{}', '')::text AS step_label,
               coalesce(r.input_json->'workflow', '{}'::jsonb)::jsonb AS workflow,
               EXISTS (SELECT 1 FROM run_nodes rn WHERE rn.org_id = t.org_id AND rn.run_id = t.run_id AND rn.node_id = t.node_id
                       AND rn.status = 'waiting' AND rn.state_json #>> '{waiting,approvalId}' = t.id)::bool AS waiting
        FROM tool_approval_requests t
        JOIN runs r ON r.id = t.run_id AND r.org_id = t.org_id
        LEFT JOIN workflow_versions v ON v.org_id = r.org_id AND v.id = r.workflow_version_id
        LEFT JOIN workflows w ON w.org_id = r.org_id AND w.id = r.workflow_id
        WHERE t.id = $2 AND t.org_id = $1
        "#,
    )
    .bind(org_id)
    .bind(id)
    .fetch_optional(pool)
    .await
}

pub async fn list_earlier_tool_decisions(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
    node_id: &str,
    id: &str,
) -> Result<Vec<EarlierToolDecisionRow>, sqlx::Error> {
    sqlx::query_as::<_, EarlierToolDecisionRow>(
        r#"
        WITH recent AS (
          SELECT r.id FROM runs r
          WHERE r.org_id = $1 AND r.workflow_id = $2::text
          ORDER BY r.created_at DESC, r.id DESC
          LIMIT 200
        )
        SELECT t.run_id, t.status, t.decided_by::text AS decided_by, t.decided_at::timestamptz AS decided_at,
               (count(*) FILTER (WHERE t.status = 'approved') OVER ())::int AS approved,
               (count(*) FILTER (WHERE t.status = 'denied') OVER ())::int AS denied
        FROM tool_approval_requests t
        JOIN recent ON t.run_id = recent.id
        WHERE t.org_id = $1 AND t.node_id = $3 AND t.id <> $4
          AND t.status IN ('approved', 'denied')
        ORDER BY t.decided_at DESC, t.id DESC
        LIMIT 5
        "#,
    )
    .bind(org_id)
    .bind(workflow_id)
    .bind(node_id)
    .bind(id)
    .fetch_all(pool)
    .await
}

pub async fn list_run_steps_finished_before(
    pool: &PgPool,
    org_id: &str,
    run_id: &str,
    node_id: &str,
    before: DateTime<Utc>,
    page_limit: i32,
) -> Result<Vec<PriorStepRow>, sqlx::Error> {
    sqlx::query_as::<_, PriorStepRow>(
        r#"
        SELECT node_id, status, finished_at, count(*) OVER ()::int AS total
        FROM run_nodes
        WHERE org_id = $1 AND run_id = $2 AND node_id <> $3
          AND finished_at IS NOT NULL AND finished_at <= $4::timestamptz
        ORDER BY finished_at DESC, node_id DESC
        LIMIT $5
        "#,
    )
    .bind(org_id)
    .bind(run_id)
    .bind(node_id)
    .bind(before)
    .bind(page_limit)
    .fetch_all(pool)
    .await
}

pub async fn list_member_emails(
    pool: &PgPool,
    org_id: &str,
    user_ids: &[String],
) -> Result<Vec<MemberEmailRow>, sqlx::Error> {
    sqlx::query_as::<_, MemberEmailRow>(
        r#"
        SELECT user_id, coalesce(email, '')::text AS email
        FROM org_members
        WHERE org_id = $1 AND user_id = ANY($2::text[])
        "#,
    )
    .bind(org_id)
    .bind(user_ids)
    .fetch_all(pool)
    .await
}

pub async fn list_agent_client_names(
    pool: &PgPool,
    org_id: &str,
    ids: &[String],
) -> Result<Vec<AgentClientNameRow>, sqlx::Error> {
    sqlx::query_as::<_, AgentClientNameRow>(
        r#"
        SELECT id, name
        FROM agent_clients
        WHERE org_id = $1 AND id = ANY($2::text[])
        "#,
    )
    .bind(org_id)
    .bind(ids)
    .fetch_all(pool)
    .await
}

pub async fn list_agent_client_creators(
    pool: &PgPool,
    org_id: &str,
    ids: &[String],
) -> Result<Vec<AgentClientCreatorRow>, sqlx::Error> {
    sqlx::query_as::<_, AgentClientCreatorRow>(
        r#"
        SELECT id, created_by
        FROM agent_clients
        WHERE org_id = $1 AND id = ANY($2::text[])
        "#,
    )
    .bind(org_id)
    .bind(ids)
    .fetch_all(pool)
    .await
}
