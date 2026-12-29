use chrono::{DateTime, Utc};
use serde_json::value::RawValue;
use serde_json::Value;
use sqlx::types::Json;
use sqlx::{FromRow, PgConnection, PgPool};

/* ------------------------- Start & Idempotency ---------------------------- */

#[derive(Debug, Clone, FromRow)]
pub struct StartIdempotencyRow {
    pub run_id: String,
    pub request_hash: Option<String>,
    pub actor: Option<String>,
}

pub async fn get_start_idempotency_run(
    pool: &PgPool,
    org_id: &str,
    idempotency_key: &str,
) -> Result<Option<StartIdempotencyRow>, sqlx::Error> {
    sqlx::query_as::<_, StartIdempotencyRow>(
        "SELECT run_id, request_hash, actor FROM run_start_idempotency \
         WHERE org_id = $1 AND idempotency_key = $2",
    )
    .bind(org_id)
    .bind(idempotency_key)
    .fetch_optional(pool)
    .await
}

pub async fn claim_start_idempotency_key_tx(
    conn: &mut PgConnection,
    org_id: &str,
    idempotency_key: &str,
    run_id: &str,
    request_hash: Option<&str>,
    actor: Option<&str>,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        "INSERT INTO run_start_idempotency (org_id, idempotency_key, run_id, request_hash, actor) \
         VALUES ($1, $2, $3, $4, $5) \
         ON CONFLICT (org_id, idempotency_key) DO NOTHING",
    )
    .bind(org_id)
    .bind(idempotency_key)
    .bind(run_id)
    .bind(request_hash)
    .bind(actor)
    .execute(conn)
    .await?;
    Ok(res.rows_affected())
}

pub async fn get_workflow_breaker_status(
    pool: &PgPool,
    org_id: &str,
    id: &str,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar::<_, String>(
        "SELECT status FROM workflows WHERE org_id = $1 AND id = $2 AND deleted_at IS NULL",
    )
    .bind(org_id)
    .bind(id)
    .fetch_optional(pool)
    .await
}

#[derive(Debug, Clone, FromRow)]
pub struct WorkflowVersionDagRow {
    pub id: String,
    pub version: i32,
    pub dag_json: Json<Box<RawValue>>,
}

pub async fn get_workflow_version_by_id(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
    version_id: &str,
) -> Result<Option<WorkflowVersionDagRow>, sqlx::Error> {
    sqlx::query_as::<_, WorkflowVersionDagRow>(
        "SELECT id, version, dag_json FROM workflow_versions \
         WHERE id = $1 AND org_id = $2 AND workflow_id = $3",
    )
    .bind(version_id)
    .bind(org_id)
    .bind(workflow_id)
    .fetch_optional(pool)
    .await
}

pub async fn get_workflow_version_any_workflow(
    pool: &PgPool,
    org_id: &str,
    version_id: &str,
) -> Result<Option<WorkflowVersionDagRow>, sqlx::Error> {
    sqlx::query_as::<_, WorkflowVersionDagRow>(
        "SELECT id, version, dag_json FROM workflow_versions WHERE id = $1 AND org_id = $2",
    )
    .bind(version_id)
    .bind(org_id)
    .fetch_optional(pool)
    .await
}

pub async fn get_latest_workflow_version_dag(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
) -> Result<Option<WorkflowVersionDagRow>, sqlx::Error> {
    sqlx::query_as::<_, WorkflowVersionDagRow>(
        "SELECT id, version, dag_json FROM workflow_versions \
         WHERE workflow_id = $1 AND org_id = $2 \
         ORDER BY version DESC LIMIT 1",
    )
    .bind(workflow_id)
    .bind(org_id)
    .fetch_optional(pool)
    .await
}

pub async fn get_latest_workflow_version_id(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar::<_, String>(
        "SELECT id FROM workflow_versions WHERE org_id = $1 AND workflow_id = $2 \
         ORDER BY version DESC LIMIT 1",
    )
    .bind(org_id)
    .bind(workflow_id)
    .fetch_optional(pool)
    .await
}

#[derive(Debug, Clone, FromRow)]
pub struct WorkflowRolloutRow {
    pub id: String,
    pub status: String,
    pub baseline_version_id: String,
    pub canary_version_id: String,
    pub traffic_percent: i32,
}

pub async fn get_latest_workflow_rollout(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
) -> Result<Option<WorkflowRolloutRow>, sqlx::Error> {
    sqlx::query_as::<_, WorkflowRolloutRow>(
        "SELECT id, status, baseline_version_id, canary_version_id, traffic_percent \
         FROM workflow_rollouts \
         WHERE org_id = $1 AND workflow_id = $2 \
         ORDER BY created_at DESC, id DESC LIMIT 1",
    )
    .bind(org_id)
    .bind(workflow_id)
    .fetch_optional(pool)
    .await
}

pub async fn lock_source_trigger_event_tx(
    conn: &mut PgConnection,
    org_id: &str,
    id: &str,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar::<_, String>(
        "SELECT id FROM trigger_events WHERE id = $1 AND org_id = $2 FOR KEY SHARE",
    )
    .bind(id)
    .bind(org_id)
    .fetch_optional(conn)
    .await
}

pub struct NewRunRow<'a> {
    pub id: &'a str,
    pub org_id: &'a str,
    pub workflow_version_id: &'a str,
    pub status: &'a str,
    pub input_json: &'a Value,
    pub created_by: Option<&'a str>,
    pub replay_mode: Option<&'a str>,
    pub validation_evidence_level: Option<&'a str>,
    pub parent_run_id: Option<&'a str>,
    pub parent_node_id: Option<&'a str>,
    pub parent_link_kind: Option<&'a str>,
    pub workflow_rollout_id: Option<&'a str>,
    pub workflow_rollout_variant: Option<&'a str>,
    pub trace_id: &'a str,
    pub workflow_id: Option<&'a str>,
    pub trigger_kind: Option<&'a str>,
}

pub async fn insert_run_tx(conn: &mut PgConnection, p: NewRunRow<'_>) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO runs (id, org_id, workflow_version_id, status, input_json, created_by, \
           replay_mode, validation_evidence_level, parent_run_id, parent_node_id, parent_link_kind, \
           workflow_rollout_id, workflow_rollout_variant, trace_id, workflow_id, trigger_kind) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16)",
    )
    .bind(p.id)
    .bind(p.org_id)
    .bind(p.workflow_version_id)
    .bind(p.status)
    .bind(Json(p.input_json))
    .bind(p.created_by)
    .bind(p.replay_mode)
    .bind(p.validation_evidence_level)
    .bind(p.parent_run_id)
    .bind(p.parent_node_id)
    .bind(p.parent_link_kind)
    .bind(p.workflow_rollout_id)
    .bind(p.workflow_rollout_variant)
    .bind(p.trace_id)
    .bind(p.workflow_id)
    .bind(p.trigger_kind)
    .execute(conn)
    .await?;
    Ok(())
}

pub async fn record_run_actor_tx(
    conn: &mut PgConnection,
    run_id: &str,
    node_id: &str,
    role: &str,
    actor: &str,
) -> Result<(), sqlx::Error> {
    if actor.is_empty() {
        return Ok(());
    }
    sqlx::query(
        "INSERT INTO run_actors (run_id, node_id, role, actor) VALUES ($1, $2, $3, $4) \
         ON CONFLICT (run_id, node_id, role, actor) DO UPDATE SET acted_at = now()",
    )
    .bind(run_id)
    .bind(node_id)
    .bind(role)
    .bind(actor)
    .execute(conn)
    .await?;
    Ok(())
}

pub async fn claim_trigger_event_start_tx(
    conn: &mut PgConnection,
    org_id: &str,
    event_id: &str,
    run_id: &str,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        "UPDATE trigger_events \
         SET status = 'started', run_id = $3, skipped_reason = NULL, \
             backfill_claim_token = NULL, backfill_claimed_at = NULL \
         WHERE org_id = $1 AND id = $2 AND status IN ('received', 'buffered') AND run_id IS NULL",
    )
    .bind(org_id)
    .bind(event_id)
    .bind(run_id)
    .execute(conn)
    .await?;
    Ok(res.rows_affected())
}

pub struct NewRunNodeRow {
    pub id: String,
    pub run_id: String,
    pub org_id: String,
    pub node_id: String,
    pub status: String,
    pub attempts: i32,
    pub state_json: Value,
    pub queue_publication_repair_after: Option<DateTime<Utc>>,
    pub queue_publication_generation: i32,
}

pub async fn insert_run_nodes_tx(
    conn: &mut PgConnection,
    rows: &[NewRunNodeRow],
) -> Result<(), sqlx::Error> {
    for row in rows {
        sqlx::query(
            "INSERT INTO run_nodes (id, run_id, org_id, node_id, status, attempts, state_json, \
               queue_publication_repair_after, queue_publication_generation) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
        )
        .bind(&row.id)
        .bind(&row.run_id)
        .bind(&row.org_id)
        .bind(&row.node_id)
        .bind(&row.status)
        .bind(row.attempts)
        .bind(Json(&row.state_json))
        .bind(row.queue_publication_repair_after)
        .bind(row.queue_publication_generation)
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

pub struct NewRunEventRow {
    pub id: String,
    pub run_id: String,
    pub org_id: String,
    pub node_id: Option<String>,
    pub event_type: String,
    pub payload: Value,
    pub created_at: DateTime<Utc>,
    pub actor: String,
}

pub async fn insert_run_events_tx(
    conn: &mut PgConnection,
    rows: &[NewRunEventRow],
) -> Result<(), sqlx::Error> {
    for row in rows {
        sqlx::query(
            "INSERT INTO run_events (id, run_id, org_id, node_id, type, payload, created_at, actor) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(&row.id)
        .bind(&row.run_id)
        .bind(&row.org_id)
        .bind(row.node_id.as_deref())
        .bind(&row.event_type)
        .bind(Json(&row.payload))
        .bind(row.created_at)
        .bind(&row.actor)
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

pub async fn notify_wake_tx(
    conn: &mut PgConnection,
    run_id: &str,
    ready: i32,
) -> Result<(), sqlx::Error> {
    let payload = format!("{run_id}:{ready}");
    sqlx::query("SELECT pg_notify('janusly_wake', $1)")
        .bind(payload)
        .execute(conn)
        .await?;
    Ok(())
}

pub async fn notify_run_events_tx(
    conn: &mut PgConnection,
    run_id: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_notify('janusly_run_events', $1)")
        .bind(run_id)
        .execute(conn)
        .await?;
    Ok(())
}

pub async fn notify_run_cancel_tx(
    conn: &mut PgConnection,
    run_id: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_notify('janusly_run_cancel', $1)")
        .bind(run_id)
        .execute(conn)
        .await?;
    Ok(())
}

/* -------------------------- Cancel & Locks -------------------------------- */

pub async fn acquire_run_completion_lock_tx(
    conn: &mut PgConnection,
    run_id: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1::text, 0))")
        .bind(run_id)
        .execute(conn)
        .await?;
    Ok(())
}

#[derive(Debug, Clone, FromRow)]
pub struct RunOwnerRow {
    pub org_id: String,
    pub status: String,
}

pub async fn get_run_owner(
    pool: &PgPool,
    run_id: &str,
) -> Result<Option<RunOwnerRow>, sqlx::Error> {
    sqlx::query_as::<_, RunOwnerRow>("SELECT org_id, status FROM runs WHERE id = $1")
        .bind(run_id)
        .fetch_optional(pool)
        .await
}

pub async fn get_run_owner_tx(
    conn: &mut PgConnection,
    run_id: &str,
) -> Result<Option<RunOwnerRow>, sqlx::Error> {
    sqlx::query_as::<_, RunOwnerRow>("SELECT org_id, status FROM runs WHERE id = $1")
        .bind(run_id)
        .fetch_optional(conn)
        .await
}

pub async fn cancel_run_tx(conn: &mut PgConnection, run_id: &str) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        "UPDATE runs SET status = 'cancelled', \
           parent_notification_after = CASE \
             WHEN parent_run_id IS NOT NULL AND parent_node_id IS NOT NULL \
                  AND (parent_link_kind = 'subworkflow' \
                       OR (parent_link_kind IS NULL AND replay_mode IS NULL)) \
             THEN now() ELSE parent_notification_after END \
         WHERE id = $1 \
           AND status NOT IN ('succeeded', 'failed', 'cancelled', 'timed_out')",
    )
    .bind(run_id)
    .execute(conn)
    .await?;
    Ok(res.rows_affected())
}

pub async fn cancel_run_nodes_tx(
    conn: &mut PgConnection,
    run_id: &str,
    state_json: &Value,
    finished_at: DateTime<Utc>,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        "UPDATE run_nodes \
         SET status = 'cancelled', \
             state_json = CASE \
               WHEN COALESCE(state_json #>> '{waiting,childRunId}', state_json #>> '{subworkflow,childRunId}') IS NOT NULL \
                 THEN jsonb_build_object( \
                   'subworkflow', \
                   jsonb_build_object('childRunId', COALESCE(state_json #>> '{waiting,childRunId}', state_json #>> '{subworkflow,childRunId}')) \
                 ) || $2::jsonb \
               ELSE $2::jsonb \
             END, \
             finished_at = $3, heartbeat_at = NULL \
         WHERE run_id = $1 AND status IN ('pending', 'queued', 'waiting')",
    )
    .bind(run_id)
    .bind(Json(state_json))
    .bind(finished_at)
    .execute(conn)
    .await?;
    Ok(res.rows_affected())
}

#[derive(Debug, Clone, FromRow)]
pub struct SubworkflowChildRow {
    pub id: String,
    pub status: String,
}

pub async fn list_subworkflow_children(
    pool: &PgPool,
    org_id: &str,
    parent_run_id: &str,
) -> Result<Vec<SubworkflowChildRow>, sqlx::Error> {
    sqlx::query_as::<_, SubworkflowChildRow>(
        "SELECT id, status FROM runs \
         WHERE org_id = $1 AND parent_run_id = $2::text AND parent_node_id IS NOT NULL \
           AND (parent_link_kind = 'subworkflow' OR (parent_link_kind IS NULL AND replay_mode IS NULL)) \
         ORDER BY status IN ('succeeded', 'failed', 'cancelled', 'timed_out'), created_at ASC, id ASC",
    )
    .bind(org_id)
    .bind(parent_run_id)
    .fetch_all(pool)
    .await
}

/* -------------------------- Tool Approvals -------------------------------- */

#[derive(Debug, Clone, FromRow)]
pub struct ToolApprovalRow {
    pub id: String,
    pub org_id: String,
    pub run_id: String,
    pub node_id: String,
    pub tool: String,
    pub params_digest: String,
    pub requester_ids: Vec<String>,
    pub status: String,
    pub decided_by: Option<String>,
}

pub async fn get_tool_approval_for_org(
    pool: &PgPool,
    org_id: &str,
    id: &str,
) -> Result<Option<ToolApprovalRow>, sqlx::Error> {
    sqlx::query_as::<_, ToolApprovalRow>(
        "SELECT id, org_id, run_id, node_id, tool, params_digest, requester_ids, status, decided_by \
         FROM tool_approval_requests WHERE id = $1 AND org_id = $2",
    )
    .bind(id)
    .bind(org_id)
    .fetch_optional(pool)
    .await
}

pub async fn get_tool_approval_for_org_tx(
    conn: &mut PgConnection,
    org_id: &str,
    id: &str,
) -> Result<Option<ToolApprovalRow>, sqlx::Error> {
    sqlx::query_as::<_, ToolApprovalRow>(
        "SELECT id, org_id, run_id, node_id, tool, params_digest, requester_ids, status, decided_by \
         FROM tool_approval_requests WHERE id = $1 AND org_id = $2",
    )
    .bind(id)
    .bind(org_id)
    .fetch_optional(conn)
    .await
}

pub async fn decide_tool_approval_tx(
    conn: &mut PgConnection,
    org_id: &str,
    id: &str,
    status: &str,
    actor: &str,
    params_digest: &str,
    require_second_person: bool,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        "UPDATE tool_approval_requests \
         SET status = $3, decided_by = $4::text, decided_at = now() \
         WHERE id = $1 AND org_id = $2 \
           AND status = 'pending' AND consumed_at IS NULL AND expires_at > now() \
           AND params_digest = $5 \
           AND (NOT $6::boolean OR $4::text <> ALL (requester_ids))",
    )
    .bind(id)
    .bind(org_id)
    .bind(status)
    .bind(actor)
    .bind(params_digest)
    .bind(require_second_person)
    .execute(conn)
    .await?;
    Ok(res.rows_affected())
}

pub async fn requeue_tool_approval_node_tx(
    conn: &mut PgConnection,
    run_id: &str,
    node_id: &str,
    approval_id: &str,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar::<_, String>(
        "UPDATE run_nodes \
         SET status = 'queued', enqueued_at = clock_timestamp(), \
             queue_publication_repair_after = clock_timestamp(), \
             queue_publication_generation = queue_publication_generation + 1 \
         WHERE run_id = $1 AND node_id = $2 AND status = 'waiting' \
           AND state_json #>> '{waiting,kind}' = 'tool_approval' \
           AND state_json #>> '{waiting,approvalId}' = $3::text \
         RETURNING id",
    )
    .bind(run_id)
    .bind(node_id)
    .bind(approval_id)
    .fetch_optional(conn)
    .await
}

pub async fn delete_wakeup_tx(
    conn: &mut PgConnection,
    run_node_id: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM run_wakeups WHERE run_node_id = $1")
        .bind(run_node_id)
        .execute(conn)
        .await?;
    Ok(())
}

/* --------------------- Workflow Resume & Backfill ------------------------- */

pub async fn lock_workflow_pause_state_tx(
    conn: &mut PgConnection,
    org_id: &str,
    workflow_id: &str,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar::<_, String>(
        "SELECT status FROM workflows WHERE org_id = $1 AND id = $2 AND deleted_at IS NULL FOR UPDATE",
    )
    .bind(org_id)
    .bind(workflow_id)
    .fetch_optional(conn)
    .await
}

pub async fn set_workflow_pause_state_tx(
    conn: &mut PgConnection,
    org_id: &str,
    workflow_id: &str,
    status: &str,
    paused_reason: Option<&str>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE workflows SET status = $3, paused_reason = $4 \
         WHERE org_id = $1 AND id = $2 AND deleted_at IS NULL",
    )
    .bind(org_id)
    .bind(workflow_id)
    .bind(status)
    .bind(paused_reason)
    .execute(conn)
    .await?;
    Ok(())
}

#[derive(Debug, Clone, FromRow)]
pub struct DegradedUpstreamRow {
    pub name: String,
    pub last_status: String,
}

pub async fn get_degraded_upstream_for_workflow_tx(
    conn: &mut PgConnection,
    org_id: &str,
    workflow_id: &str,
) -> Result<Option<DegradedUpstreamRow>, sqlx::Error> {
    sqlx::query_as::<_, DegradedUpstreamRow>(
        "SELECT s.name, COALESCE(s.last_status, '')::text AS last_status \
         FROM upstream_health_sources s \
         JOIN LATERAL ( \
           SELECT v.upstream_health_sources FROM workflow_versions v \
           WHERE v.org_id = s.org_id AND v.workflow_id = $2 \
           ORDER BY v.version DESC LIMIT 1 \
         ) latest ON true \
         WHERE s.org_id = $1 AND s.enabled AND s.last_degraded \
           AND latest.upstream_health_sources @> jsonb_build_array(s.name) \
         ORDER BY s.name LIMIT 1",
    )
    .bind(org_id)
    .bind(workflow_id)
    .fetch_optional(conn)
    .await
}

pub async fn resume_upstream_paused_workflow_tx(
    conn: &mut PgConnection,
    org_id: &str,
    workflow_id: &str,
) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar::<_, String>(
        "UPDATE workflows AS w \
         SET status = 'active', paused_reason = NULL \
         WHERE w.org_id = $1 AND w.id = $2::text AND w.deleted_at IS NULL \
           AND w.status = 'paused_upstream_degraded' \
           AND NOT EXISTS ( \
             SELECT 1 FROM upstream_health_sources AS s \
             WHERE s.org_id = w.org_id AND s.enabled = true AND s.last_degraded = true \
               AND (SELECT v.upstream_health_sources FROM workflow_versions AS v \
                    WHERE v.org_id = w.org_id AND v.workflow_id = w.id \
                    ORDER BY v.version DESC LIMIT 1) @> jsonb_build_array(s.name) \
           ) \
         RETURNING w.id",
    )
    .bind(org_id)
    .bind(workflow_id)
    .fetch_all(conn)
    .await
}

#[derive(Debug, Clone, FromRow)]
pub struct BufferedTriggerEventRow {
    pub id: String,
    pub node_id: String,
    pub payload_json: Json<Box<RawValue>>,
    pub created_at: DateTime<Utc>,
    pub workflow_version_id: Option<String>,
    pub workflow_rollout_id: Option<String>,
    pub workflow_rollout_variant: Option<String>,
}

pub async fn claim_buffered_trigger_events(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
    claim_token: &str,
    page_limit: i64,
) -> Result<Vec<BufferedTriggerEventRow>, sqlx::Error> {
    sqlx::query_as::<_, BufferedTriggerEventRow>(
        "UPDATE trigger_events SET backfill_claim_token = $3, backfill_claimed_at = now() \
         WHERE trigger_events.id IN ( \
           SELECT te.id FROM trigger_events te \
           WHERE te.org_id = $1 AND te.workflow_id = $2 AND te.status = 'buffered' \
             AND (te.backfill_claim_token IS NULL OR te.backfill_claimed_at < now() - interval '5 minutes') \
             AND EXISTS (SELECT 1 FROM workflows w WHERE w.org_id = te.org_id AND w.id = te.workflow_id \
                         AND w.status = 'active' AND w.deleted_at IS NULL) \
           ORDER BY te.created_at ASC \
           LIMIT $4 \
           FOR UPDATE SKIP LOCKED \
         ) \
         RETURNING trigger_events.id, trigger_events.node_id, trigger_events.payload_json, \
                   trigger_events.created_at, trigger_events.workflow_version_id, \
                   trigger_events.workflow_rollout_id, trigger_events.workflow_rollout_variant",
    )
    .bind(org_id)
    .bind(workflow_id)
    .bind(claim_token)
    .bind(page_limit)
    .fetch_all(pool)
    .await
}

pub async fn count_buffered_trigger_events(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar::<_, i64>(
        "SELECT count(*) FROM trigger_events te \
         WHERE te.org_id = $1 AND te.workflow_id = $2 AND te.status = 'buffered' \
           AND (te.backfill_claim_token IS NULL OR te.backfill_claimed_at < now() - interval '5 minutes')",
    )
    .bind(org_id)
    .bind(workflow_id)
    .fetch_one(pool)
    .await
}

pub async fn release_buffered_trigger_event_claims(
    pool: &PgPool,
    org_id: &str,
    claim_token: &str,
    ids: &[String],
) -> Result<(), sqlx::Error> {
    if ids.is_empty() {
        return Ok(());
    }
    sqlx::query(
        "UPDATE trigger_events SET backfill_claim_token = NULL, backfill_claimed_at = NULL \
         WHERE org_id = $1 AND status = 'buffered' AND backfill_claim_token = $2 AND id = ANY($3::text[])",
    )
    .bind(org_id)
    .bind(claim_token)
    .bind(ids)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn fail_claimed_trigger_event(
    pool: &PgPool,
    org_id: &str,
    id: &str,
    claim_token: &str,
    reason: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE trigger_events \
         SET status = 'failed', skipped_reason = $4::text, \
             backfill_claim_token = NULL, backfill_claimed_at = NULL \
         WHERE org_id = $1 AND id = $2 AND status = 'buffered' AND backfill_claim_token = $3",
    )
    .bind(org_id)
    .bind(id)
    .bind(claim_token)
    .bind(reason)
    .execute(pool)
    .await?;
    Ok(())
}

#[derive(Debug, Clone, FromRow)]
pub struct WorkflowTriggerEventRow {
    pub id: String,
    pub trigger_type: String,
    pub payload_json: Json<Box<RawValue>>,
}

pub async fn get_workflow_trigger_event(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
    id: &str,
) -> Result<Option<WorkflowTriggerEventRow>, sqlx::Error> {
    sqlx::query_as::<_, WorkflowTriggerEventRow>(
        "SELECT id, trigger_type, payload_json FROM trigger_events \
         WHERE org_id = $1 AND workflow_id = $2 AND id = $3",
    )
    .bind(org_id)
    .bind(workflow_id)
    .bind(id)
    .fetch_optional(pool)
    .await
}

/* ---------------- Run Resume, Draft-Test & Rerun Queries ------------------ */

#[derive(Debug, Clone, FromRow)]
pub struct RunLookupRow {
    pub id: String,
    pub org_id: String,
    pub workflow_version_id: String,
    pub status: String,
    pub input_json: Json<Box<RawValue>>,
    pub output_json: Option<Json<Box<RawValue>>>,
    pub parent_run_id: Option<String>,
    pub parent_node_id: Option<String>,
    pub replay_mode: Option<String>,
    pub created_by: Option<String>,
}

pub async fn get_run_for_org(
    pool: &PgPool,
    org_id: &str,
    run_id: &str,
) -> Result<Option<RunLookupRow>, sqlx::Error> {
    sqlx::query_as::<_, RunLookupRow>(
        "SELECT id, org_id, workflow_version_id, status, input_json, output_json, \
                parent_run_id, parent_node_id, replay_mode, created_by \
         FROM runs WHERE id = $1 AND org_id = $2",
    )
    .bind(run_id)
    .bind(org_id)
    .fetch_optional(pool)
    .await
}

#[derive(Debug, Clone, FromRow)]
pub struct RunExecutionRow {
    pub status: String,
    pub org_id: String,
    pub workflow_version_id: String,
    pub input_json: Json<Box<RawValue>>,
    pub replay_mode: Option<String>,
    pub parent_link_kind: Option<String>,
}

pub async fn get_run_execution_tx(
    conn: &mut PgConnection,
    run_id: &str,
) -> Result<Option<RunExecutionRow>, sqlx::Error> {
    sqlx::query_as::<_, RunExecutionRow>(
        "SELECT status, org_id, workflow_version_id, input_json, replay_mode, parent_link_kind \
         FROM runs WHERE id = $1",
    )
    .bind(run_id)
    .fetch_optional(conn)
    .await
}

#[derive(Debug, Clone, FromRow)]
pub struct RunHeaderRow {
    pub status: String,
    pub org_id: String,
    pub workflow_version_id: String,
    pub replay_mode: Option<String>,
}

pub async fn get_run_header_tx(
    conn: &mut PgConnection,
    run_id: &str,
) -> Result<Option<RunHeaderRow>, sqlx::Error> {
    sqlx::query_as::<_, RunHeaderRow>(
        "SELECT status, org_id, workflow_version_id, replay_mode FROM runs WHERE id = $1",
    )
    .bind(run_id)
    .fetch_optional(conn)
    .await
}

#[derive(Debug, Clone, FromRow)]
pub struct RunParentLinkRow {
    pub id: String,
    pub org_id: String,
    pub status: String,
    pub parent_run_id: Option<String>,
    pub parent_node_id: Option<String>,
    pub parent_link_kind: Option<String>,
    pub replay_mode: Option<String>,
    pub output_json: Option<Json<Box<RawValue>>>,
    pub parent_notification_after: Option<DateTime<Utc>>,
}

pub async fn get_run_parent_link(
    pool: &PgPool,
    run_id: &str,
) -> Result<Option<RunParentLinkRow>, sqlx::Error> {
    sqlx::query_as::<_, RunParentLinkRow>(
        "SELECT id, org_id, status, parent_run_id, parent_node_id, parent_link_kind, \
                replay_mode, output_json, parent_notification_after \
         FROM runs WHERE id = $1",
    )
    .bind(run_id)
    .fetch_optional(pool)
    .await
}

pub async fn run_has_live_subworkflow_child(
    pool: &PgPool,
    org_id: &str,
    run_id: &str,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS ( \
           SELECT 1 FROM runs \
           WHERE org_id = $1 AND parent_run_id = $2::text \
             AND (parent_link_kind = 'subworkflow' OR (parent_link_kind IS NULL AND replay_mode IS NULL)) \
             AND status NOT IN ('succeeded', 'failed', 'cancelled', 'timed_out') \
         )",
    )
    .bind(org_id)
    .bind(run_id)
    .fetch_one(pool)
    .await
}

pub async fn lock_source_run_tx(
    conn: &mut PgConnection,
    org_id: &str,
    run_id: &str,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar::<_, String>(
        "SELECT status FROM runs WHERE id = $1 AND org_id = $2 FOR KEY SHARE",
    )
    .bind(run_id)
    .bind(org_id)
    .fetch_optional(conn)
    .await
}

#[derive(Debug, Clone, FromRow)]
pub struct RunNodeRow {
    pub id: String,
    pub node_id: String,
    pub status: String,
    pub attempts: Option<i32>,
    pub state_json: Json<Box<RawValue>>,
    pub error_json: Option<Json<Box<RawValue>>>,
    pub finished_at: Option<DateTime<Utc>>,
}

pub async fn get_run_node(
    pool: &PgPool,
    run_id: &str,
    node_id: &str,
) -> Result<Option<RunNodeRow>, sqlx::Error> {
    sqlx::query_as::<_, RunNodeRow>(
        "SELECT id, node_id, status, attempts, state_json, error_json, finished_at \
         FROM run_nodes WHERE run_id = $1 AND node_id = $2",
    )
    .bind(run_id)
    .bind(node_id)
    .fetch_optional(pool)
    .await
}

pub async fn get_run_node_tx(
    conn: &mut PgConnection,
    run_id: &str,
    node_id: &str,
) -> Result<Option<RunNodeRow>, sqlx::Error> {
    sqlx::query_as::<_, RunNodeRow>(
        "SELECT id, node_id, status, attempts, state_json, error_json, finished_at \
         FROM run_nodes WHERE run_id = $1 AND node_id = $2",
    )
    .bind(run_id)
    .bind(node_id)
    .fetch_optional(conn)
    .await
}

pub async fn list_run_nodes_for_org(
    pool: &PgPool,
    org_id: &str,
    run_id: &str,
) -> Result<Vec<RunNodeRow>, sqlx::Error> {
    sqlx::query_as::<_, RunNodeRow>(
        "SELECT id, node_id, status, attempts, state_json, error_json, finished_at \
         FROM run_nodes WHERE run_id = $1 AND org_id = $2",
    )
    .bind(run_id)
    .bind(org_id)
    .fetch_all(pool)
    .await
}

pub async fn list_run_nodes_by_run_tx(
    conn: &mut PgConnection,
    run_id: &str,
) -> Result<Vec<RunNodeRow>, sqlx::Error> {
    sqlx::query_as::<_, RunNodeRow>(
        "SELECT id, node_id, status, attempts, state_json, error_json, finished_at \
         FROM run_nodes WHERE run_id = $1",
    )
    .bind(run_id)
    .fetch_all(conn)
    .await
}

#[derive(Debug, Clone, FromRow)]
pub struct RunNodeStatusRow {
    pub node_id: String,
    pub status: String,
}

pub async fn list_run_node_statuses_tx(
    conn: &mut PgConnection,
    run_id: &str,
) -> Result<Vec<RunNodeStatusRow>, sqlx::Error> {
    sqlx::query_as::<_, RunNodeStatusRow>(
        "SELECT node_id, status FROM run_nodes WHERE run_id = $1",
    )
    .bind(run_id)
    .fetch_all(conn)
    .await
}

pub async fn mark_waiting_node_succeeded_tx(
    conn: &mut PgConnection,
    run_id: &str,
    node_id: &str,
    state_json: &Value,
    finished_at: DateTime<Utc>,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar::<_, String>(
        "UPDATE run_nodes \
         SET status = 'succeeded', state_json = $3, finished_at = $4 \
         WHERE run_id = $1 AND node_id = $2 \
           AND status = 'waiting' \
           AND state_json #>> '{waiting,kind}' IS DISTINCT FROM 'tool_approval' \
         RETURNING id",
    )
    .bind(run_id)
    .bind(node_id)
    .bind(Json(state_json))
    .bind(finished_at)
    .fetch_optional(conn)
    .await
}

pub async fn skip_run_node_tx(
    conn: &mut PgConnection,
    run_id: &str,
    node_id: &str,
    state_json: &Value,
    finished_at: DateTime<Utc>,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        "UPDATE run_nodes SET status = 'skipped', state_json = $3, finished_at = $4 \
         WHERE run_id = $1 AND node_id = $2 AND status = 'pending'",
    )
    .bind(run_id)
    .bind(node_id)
    .bind(Json(state_json))
    .bind(finished_at)
    .execute(conn)
    .await?;
    Ok(res.rows_affected())
}

pub async fn queue_run_node_tx(
    conn: &mut PgConnection,
    run_id: &str,
    node_id: &str,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        "UPDATE run_nodes \
         SET status = 'queued', attempts = 1, enqueued_at = clock_timestamp(), \
             queue_publication_repair_after = clock_timestamp(), \
             queue_publication_generation = queue_publication_generation + 1 \
         WHERE run_id = $1 AND node_id = $2 AND status = 'pending'",
    )
    .bind(run_id)
    .bind(node_id)
    .execute(conn)
    .await?;
    Ok(res.rows_affected())
}

pub async fn demote_queued_run_nodes_tx(
    conn: &mut PgConnection,
    run_id: &str,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        "UPDATE run_nodes SET status = 'pending', attempts = 0, heartbeat_at = NULL \
         WHERE run_id = $1 AND status = 'queued'",
    )
    .bind(run_id)
    .execute(conn)
    .await?;
    Ok(res.rows_affected())
}

pub async fn mark_run_terminal_from_running_tx(
    conn: &mut PgConnection,
    run_id: &str,
    status: &str,
    output_json: Option<&Value>,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        "UPDATE runs SET status = $2, output_json = $3, \
             parent_notification_after = CASE \
               WHEN parent_run_id IS NOT NULL AND parent_node_id IS NOT NULL \
                    AND (parent_link_kind = 'subworkflow' \
                         OR (parent_link_kind IS NULL AND replay_mode IS NULL)) \
               THEN now() ELSE parent_notification_after END \
         WHERE id = $1 AND status = 'running'",
    )
    .bind(run_id)
    .bind(status)
    .bind(output_json.map(Json))
    .execute(conn)
    .await?;
    Ok(res.rows_affected())
}

pub async fn mark_waiting_subworkflow_succeeded_tx(
    conn: &mut PgConnection,
    parent_run_id: &str,
    parent_node_id: &str,
    state_json: &Value,
    finished_at: DateTime<Utc>,
    child_run_id: &str,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        "UPDATE run_nodes SET status = 'succeeded', state_json = $3, finished_at = $4 \
         WHERE run_id = $1 AND node_id = $2 AND status = 'waiting' \
           AND state_json -> 'waiting' ->> 'childRunId' = $5::text",
    )
    .bind(parent_run_id)
    .bind(parent_node_id)
    .bind(Json(state_json))
    .bind(finished_at)
    .bind(child_run_id)
    .execute(conn)
    .await?;
    Ok(res.rows_affected())
}

pub async fn mark_waiting_subworkflow_failed_tx(
    conn: &mut PgConnection,
    parent_run_id: &str,
    parent_node_id: &str,
    error_json: &Value,
    finished_at: DateTime<Utc>,
    child_run_id: &str,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        "UPDATE run_nodes SET status = 'failed', error_json = $3, finished_at = $4 \
         WHERE run_id = $1 AND node_id = $2 AND status = 'waiting' \
           AND state_json -> 'waiting' ->> 'childRunId' = $5::text",
    )
    .bind(parent_run_id)
    .bind(parent_node_id)
    .bind(Json(error_json))
    .bind(finished_at)
    .bind(child_run_id)
    .execute(conn)
    .await?;
    Ok(res.rows_affected())
}

pub async fn clear_parent_notification(
    pool: &PgPool,
    run_id: &str,
    status: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE runs SET parent_notification_after = NULL WHERE id = $1 AND status = $2")
        .bind(run_id)
        .bind(status)
        .execute(pool)
        .await?;
    Ok(())
}

#[derive(Debug, Clone, FromRow)]
pub struct FirstFailedNodeRow {
    pub node_id: String,
    pub error_json: Option<Json<Box<RawValue>>>,
}

pub async fn get_first_failed_run_node(
    pool: &PgPool,
    run_id: &str,
) -> Result<Option<FirstFailedNodeRow>, sqlx::Error> {
    sqlx::query_as::<_, FirstFailedNodeRow>(
        "SELECT node_id, error_json FROM run_nodes \
         WHERE run_id = $1 AND status = 'failed' \
         ORDER BY finished_at ASC NULLS LAST, node_id ASC LIMIT 1",
    )
    .bind(run_id)
    .fetch_optional(pool)
    .await
}

pub async fn record_playbook_validation_tx(
    conn: &mut PgConnection,
    org_id: &str,
    playbook_id: &str,
    validation_run_id: &str,
    succeeded: bool,
) -> Result<(), sqlx::Error> {
    if succeeded {
        sqlx::query(
            "UPDATE recovery_playbooks \
             SET last_validation_run_id = $3, last_validated_at = now(), \
                 updated_at = now(), updated_by = 'system' \
             WHERE org_id = $1 AND id = $2",
        )
        .bind(org_id)
        .bind(playbook_id)
        .bind(validation_run_id)
        .execute(conn)
        .await?;
    } else {
        sqlx::query(
            "UPDATE recovery_playbooks \
             SET status = 'retired', last_validation_run_id = $3, \
                 retired_at = now(), updated_at = now(), updated_by = 'system' \
             WHERE org_id = $1 AND id = $2 AND status <> 'retired'",
        )
        .bind(org_id)
        .bind(playbook_id)
        .bind(validation_run_id)
        .execute(conn)
        .await?;
    }
    Ok(())
}
