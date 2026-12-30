//! SQLx queries for alert policies/dispatches, tool-level approvals, circuit breakers,
//! and MCP tool execution lookups.

use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::types::Json;
use sqlx::{PgConnection, PgPool};

/* -------------------------- Alerts & Slack Users -------------------------- */

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct AlertPolicyRow {
    pub id: String,
    pub org_id: String,
    pub name: String,
    pub trigger: String,
    pub parameters: Json<Value>,
    pub channels: Json<Value>,
    pub cooldown_seconds: i32,
}

pub async fn list_enabled_alert_policies(
    pool: &PgPool,
    org_id: &str,
    trigger: &str,
) -> Result<Vec<AlertPolicyRow>, sqlx::Error> {
    sqlx::query_as::<_, AlertPolicyRow>(
        "SELECT id, org_id, name, trigger, parameters, channels, cooldown_seconds \
         FROM alert_policies \
         WHERE org_id = $1 AND trigger = $2 AND enabled \
         ORDER BY created_at ASC LIMIT 100",
    )
    .bind(org_id)
    .bind(trigger)
    .fetch_all(pool)
    .await
}

pub async fn acquire_alert_dedupe_lock_tx(
    conn: &mut PgConnection,
    lock_key: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1::text, 0))")
        .bind(lock_key)
        .execute(conn)
        .await
        .map(|_| ())
}

#[allow(clippy::too_many_arguments)]
pub async fn claim_alert_dispatch_tx(
    conn: &mut PgConnection,
    id: &str,
    org_id: &str,
    policy_id: &str,
    dedupe_key: &str,
    trigger_payload: &Value,
    since: DateTime<Utc>,
) -> Result<u64, sqlx::Error> {
    sqlx::query(
        "INSERT INTO alert_dispatches (id, org_id, policy_id, dedupe_key, outcome, channel_results, trigger_payload) \
         SELECT $1, $2, $3, $4, 'failed', '[]'::jsonb, $5 \
         WHERE NOT EXISTS ( \
           SELECT 1 FROM alert_dispatches recent \
           WHERE recent.org_id = $2 AND recent.policy_id = $3 \
             AND recent.dedupe_key = $4 \
             AND recent.dispatched_at >= $6 \
             AND (recent.outcome = 'delivered' OR recent.dispatched_at >= now() - interval '1 minute' \
               OR NOT jsonb_path_exists(recent.channel_results, \
                 '$[*].error ? (@ like_regex \"^delivery_(http_|unreachable$)\")') \
               OR jsonb_path_exists(recent.channel_results, \
                 '$[*].error ? (@ like_regex \"^delivery_(failed|timeout|http_504)$\")')) \
         )",
    )
    .bind(id)
    .bind(org_id)
    .bind(policy_id)
    .bind(dedupe_key)
    .bind(Json(trigger_payload))
    .bind(since)
    .execute(conn)
    .await
    .map(|r| r.rows_affected())
}

pub async fn settle_alert_dispatch(
    pool: &PgPool,
    id: &str,
    outcome: &str,
    channel_results: &Value,
) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE alert_dispatches SET outcome = $2, channel_results = $3 WHERE id = $1")
        .bind(id)
        .bind(outcome)
        .bind(Json(channel_results))
        .execute(pool)
        .await
        .map(|_| ())
}

pub async fn list_slack_user_ids_for_member(
    pool: &PgPool,
    org_id: &str,
    user_id: &str,
) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar::<_, String>(
        "SELECT DISTINCT (m.value->>'slackUserId')::text AS slack_user_id \
         FROM org_members o \
         JOIN slack_interaction_connections c ON c.org_id = o.org_id AND c.enabled \
         CROSS JOIN LATERAL jsonb_path_query(c.user_mappings, '$[*]') AS m(value) \
         WHERE o.org_id = $1 AND o.user_id = $2 \
           AND m.value->>'userId' = o.user_id AND m.value->>'slackUserId' IS NOT NULL",
    )
    .bind(org_id)
    .bind(user_id)
    .fetch_all(pool)
    .await
}

/* ----------------------------- Tool Approvals ----------------------------- */

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct CredentialRevisionRow {
    pub id: String,
    pub kind: String,
    pub secret_ref: String,
    pub updated_at: DateTime<Utc>,
}

pub async fn get_credential_by_org_name_tx(
    conn: &mut PgConnection,
    org_id: &str,
    name: &str,
) -> Result<Option<CredentialRevisionRow>, sqlx::Error> {
    sqlx::query_as::<_, CredentialRevisionRow>(
        "SELECT id, kind, secret_ref, updated_at FROM credentials \
         WHERE org_id = $1 AND name = $2 \
         LIMIT 1",
    )
    .bind(org_id)
    .bind(name)
    .fetch_optional(conn)
    .await
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ToolApprovalRequestRow {
    pub id: String,
    pub org_id: String,
    pub run_id: String,
    pub node_id: String,
    pub tool: String,
    pub params_json: Json<Value>,
    pub params_digest: String,
    pub requester_ids: Vec<String>,
    pub status: String,
    pub decided_by: Option<String>,
    pub decided_at: Option<DateTime<Utc>>,
    pub consumed_at: Option<DateTime<Utc>>,
    pub expires_at: DateTime<Utc>,
    pub eligible_approvers: Option<i32>,
}

pub async fn has_live_tool_approval(
    pool: &PgPool,
    run_id: &str,
    node_id: &str,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM tool_approval_requests \
         WHERE run_id = $1 AND node_id = $2 AND consumed_at IS NULL)",
    )
    .bind(run_id)
    .bind(node_id)
    .fetch_one(pool)
    .await
}

pub async fn get_live_tool_approval_tx(
    conn: &mut PgConnection,
    run_id: &str,
    node_id: &str,
) -> Result<Option<ToolApprovalRequestRow>, sqlx::Error> {
    sqlx::query_as::<_, ToolApprovalRequestRow>(
        "SELECT id, org_id, run_id, node_id, tool, params_json, params_digest, \
                requester_ids, status, decided_by, decided_at, consumed_at, expires_at, \
                eligible_approvers \
         FROM tool_approval_requests \
         WHERE run_id = $1 AND node_id = $2 AND consumed_at IS NULL \
         FOR UPDATE",
    )
    .bind(run_id)
    .bind(node_id)
    .fetch_optional(conn)
    .await
}

pub async fn list_tool_approval_requesters_tx(
    conn: &mut PgConnection,
    run_id: &str,
    node_id: &str,
    max_depth: i32,
) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar::<_, String>(
        "WITH RECURSIVE lineage (id, parent_run_id, follow, via_subworkflow, own, depth) AS ( \
           SELECT r.id, r.parent_run_id, \
                  r.parent_link_kind IN ('rerun', 'replay') OR (r.parent_node_id IS NOT NULL AND coalesce(r.parent_link_kind, 'subworkflow') = 'subworkflow'), \
                  r.parent_node_id IS NOT NULL AND coalesce(r.parent_link_kind, 'subworkflow') = 'subworkflow', \
                  true, 0 \
           FROM runs r WHERE r.id = $1 \
           UNION ALL \
           SELECT p.id, p.parent_run_id, \
                  p.parent_link_kind IN ('rerun', 'replay') OR (p.parent_node_id IS NOT NULL AND coalesce(p.parent_link_kind, 'subworkflow') = 'subworkflow'), \
                  p.parent_node_id IS NOT NULL AND coalesce(p.parent_link_kind, 'subworkflow') = 'subworkflow', \
                  l.own AND l.via_subworkflow, l.depth + 1 \
           FROM runs p JOIN lineage l ON p.id = l.parent_run_id \
           WHERE l.follow AND l.depth < $3 \
         ), \
         tree (id, depth) AS ( \
           SELECT l.id, 0 FROM lineage l \
           UNION \
           SELECT c.id, t.depth + 1 FROM runs c JOIN tree t ON c.parent_run_id = t.id \
           WHERE c.parent_node_id IS NOT NULL AND coalesce(c.parent_link_kind, 'subworkflow') = 'subworkflow' \
             AND t.depth < $3 \
         ), \
         started AS ( \
           SELECT r.id, r.created_by, r.trigger_kind, r.workflow_version_id, l.own FROM runs r JOIN lineage l ON r.id = l.id \
         ), \
         found AS ( \
           SELECT DISTINCT actor::text AS actor FROM ( \
             SELECT created_by AS actor FROM started \
             UNION ALL \
             SELECT a.actor FROM run_actors a JOIN tree t ON a.run_id = t.id WHERE a.role <> 'redrive' \
             UNION ALL \
             SELECT a.actor FROM run_actors a JOIN lineage l ON a.run_id = l.id WHERE a.role = 'redrive' \
             UNION ALL \
             SELECT unnest(t.requester_ids) FROM tool_approval_requests t \
             WHERE t.run_id = $1 AND t.node_id = $2 \
             UNION ALL \
             SELECT v.created_by FROM workflow_versions v JOIN started s ON v.id = s.workflow_version_id \
             WHERE NOT EXISTS ( \
               SELECT 1 FROM started h \
               WHERE h.own AND coalesce(h.created_by, '') <> '' AND h.created_by NOT LIKE 'system:%' AND h.trigger_kind IS NULL \
                 AND NOT EXISTS (SELECT 1 FROM run_actors sa WHERE sa.run_id = h.id AND sa.role = 'service') \
             ) \
           ) actors \
           WHERE actor IS NOT NULL AND actor <> '' \
         ) \
         SELECT f.actor FROM found f \
         UNION \
         SELECT ac.created_by FROM found f \
         JOIN agent_clients ac ON f.actor LIKE 'agent:%' AND ac.id = substr(f.actor, 7) \
           AND ac.org_id = (SELECT r.org_id FROM runs r WHERE r.id = $1) \
         ORDER BY actor",
    )
    .bind(run_id)
    .bind(node_id)
    .bind(max_depth)
    .fetch_all(conn)
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn insert_tool_approval_tx(
    conn: &mut PgConnection,
    id: &str,
    org_id: &str,
    run_id: &str,
    node_id: &str,
    tool: &str,
    params_json: &Value,
    params_digest: &str,
    requester_ids: &[String],
    eligible_approvers: Option<i32>,
) -> Result<ToolApprovalRequestRow, sqlx::Error> {
    sqlx::query_as::<_, ToolApprovalRequestRow>(
        "INSERT INTO tool_approval_requests \
           (id, org_id, run_id, node_id, tool, params_json, params_digest, requester_ids, eligible_approvers, expires_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8::text[], $9, now() + interval '30 minutes') \
         RETURNING id, org_id, run_id, node_id, tool, params_json, params_digest, \
                   requester_ids, status, decided_by, decided_at, consumed_at, expires_at, \
                   eligible_approvers",
    )
    .bind(id)
    .bind(org_id)
    .bind(run_id)
    .bind(node_id)
    .bind(tool)
    .bind(Json(params_json))
    .bind(params_digest)
    .bind(requester_ids)
    .bind(eligible_approvers)
    .fetch_one(conn)
    .await
}

pub async fn expire_tool_approval_tx(
    conn: &mut PgConnection,
    id: &str,
) -> Result<u64, sqlx::Error> {
    sqlx::query(
        "UPDATE tool_approval_requests SET status = 'expired' \
         WHERE id = $1 AND status = 'pending' AND consumed_at IS NULL AND expires_at <= now()",
    )
    .bind(id)
    .execute(conn)
    .await
    .map(|r| r.rows_affected())
}

pub async fn consume_tool_approval_tx(
    conn: &mut PgConnection,
    id: &str,
) -> Result<Option<bool>, sqlx::Error> {
    sqlx::query_scalar::<_, bool>(
        "UPDATE tool_approval_requests SET consumed_at = now() \
         WHERE id = $1 AND consumed_at IS NULL AND status <> 'pending' \
         RETURNING status <> 'approved' OR now() <= decided_at + interval '30 minutes' AS in_time",
    )
    .bind(id)
    .fetch_optional(conn)
    .await
}

/* ---------------------------- Circuit Breaker ----------------------------- */

pub async fn get_workflow_breaker_status(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar::<_, String>(
        "SELECT status FROM workflows WHERE org_id = $1 AND id = $2 AND deleted_at IS NULL",
    )
    .bind(org_id)
    .bind(workflow_id)
    .fetch_optional(pool)
    .await
}

pub async fn count_recent_workflow_run_statuses(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
    limit: i64,
) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar::<_, String>(
        "SELECT r.status FROM runs r \
         LEFT JOIN workflow_versions v ON v.id = r.workflow_version_id AND v.org_id = r.org_id \
         WHERE r.org_id = $1 \
           AND COALESCE(v.workflow_id, r.workflow_version_id) = $2 \
           AND r.replay_mode IS NULL \
           AND r.parent_link_kind IS DISTINCT FROM 'rerun' \
           AND r.status IN ('succeeded', 'failed') \
         ORDER BY r.created_at DESC \
         LIMIT $3",
    )
    .bind(org_id)
    .bind(workflow_id)
    .bind(limit)
    .fetch_all(pool)
    .await
}

pub async fn trip_workflow_circuit_breaker_tx(
    conn: &mut PgConnection,
    org_id: &str,
    workflow_id: &str,
    reason: &str,
) -> Result<u64, sqlx::Error> {
    sqlx::query(
        "UPDATE workflows SET status = 'paused_circuit_breaker', paused_reason = $3 \
         WHERE org_id = $1 AND id = $2 AND status = 'active' AND deleted_at IS NULL",
    )
    .bind(org_id)
    .bind(workflow_id)
    .bind(reason)
    .execute(conn)
    .await
    .map(|r| r.rows_affected())
}

/* ------------------------- Sheet Append Lock ------------------------------ */

/// Tries once: a caller that waits in the database pins a pooled connection.
pub async fn try_sheet_lock_tx(
    conn: &mut PgConnection,
    lock_key: &str,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT pg_try_advisory_xact_lock(hashtextextended($1::text, 0))")
        .bind(lock_key)
        .fetch_one(conn)
        .await
}
