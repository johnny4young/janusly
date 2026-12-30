use chrono::{DateTime, Utc};
use serde_json::Value;
use serde_json::value::RawValue;
use sqlx::types::Json;
use sqlx::{PgConnection, PgPool};

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ClaimedNodeRow {
    pub id: String,
    pub run_id: String,
    pub org_id: String,
    pub node_id: String,
    pub attempt: i32,
    pub queue_publication_generation: i32,
    pub queue_wait_seconds: f64,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct RunExecutionRow {
    pub status: String,
    pub org_id: String,
    pub workflow_version_id: String,
    pub input_json: Option<Json<Box<RawValue>>>,
    pub replay_mode: Option<String>,
    pub parent_link_kind: Option<String>,
    pub trace_id: Option<String>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct RunHeaderRow {
    pub status: String,
    pub org_id: String,
    pub workflow_version_id: String,
    pub replay_mode: Option<String>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct RunNodeContextRow {
    pub node_id: String,
    pub status: String,
    pub attempts: Option<i32>,
    pub state_json: Option<Json<Box<RawValue>>>,
    pub error_json: Option<Json<Box<RawValue>>>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct RunNodeStatusRow {
    pub node_id: String,
    pub status: String,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct RunNodeClaimRow {
    pub status: String,
    pub queue_publication_generation: i32,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct DueWaitingWakeupRow {
    pub run_node_id: String,
    pub run_id: String,
    pub node_id: String,
    pub wake_at: DateTime<Utc>,
    pub reason: String,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct RunParentLinkRow {
    pub parent_run_id: Option<String>,
    pub parent_node_id: Option<String>,
    pub parent_link_kind: Option<String>,
    pub replay_mode: Option<String>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct RoutingStatRow {
    pub node_id: String,
    pub mean_reward: f32,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct SemanticCaseCountRow {
    pub total: i64,
    pub open_quarantines: i64,
}

pub async fn lock_claimable_run_nodes_tx(
    conn: &mut PgConnection,
    batch_size: i32,
) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar::<_, String>(
        "SELECT rn.id \
         FROM run_nodes rn \
         WHERE rn.status = 'queued' \
           AND rn.enqueued_at <= now() \
           AND EXISTS (SELECT 1 FROM runs r WHERE r.id = rn.run_id AND (r.status = 'running') IS TRUE) \
           AND NOT EXISTS ( \
             SELECT 1 FROM run_wakeups w \
             WHERE w.run_node_id = rn.id AND w.wake_at > now() \
           ) \
         ORDER BY rn.enqueued_at, rn.id \
         LIMIT $1 \
         FOR UPDATE OF rn SKIP LOCKED",
    )
    .bind(batch_size)
    .fetch_all(conn)
    .await
}

pub async fn mark_locked_nodes_running_tx(
    conn: &mut PgConnection,
    ids: &[String],
) -> Result<Vec<ClaimedNodeRow>, sqlx::Error> {
    sqlx::query_as::<_, ClaimedNodeRow>(
        "UPDATE run_nodes \
         SET status = 'running', started_at = now(), heartbeat_at = now(), \
             queue_publication_repair_after = NULL \
         WHERE id = ANY($1::text[]) \
           AND status = 'queued' \
           AND enqueued_at <= now() \
           AND NOT EXISTS ( \
             SELECT 1 FROM run_wakeups w \
             WHERE w.run_node_id = run_nodes.id AND w.wake_at > now() \
           ) \
         RETURNING id, run_id, org_id, node_id, COALESCE(attempts, 1)::int AS attempt, \
           queue_publication_generation, \
           GREATEST(EXTRACT(EPOCH FROM clock_timestamp() - enqueued_at), 0)::float8 \
             AS queue_wait_seconds",
    )
    .bind(ids)
    .fetch_all(conn)
    .await
}

pub async fn touch_run_node_heartbeat(
    pool: &PgPool,
    run_id: &str,
    node_id: &str,
    claim_generation: i32,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        "UPDATE run_nodes SET heartbeat_at = now() \
         WHERE run_id = $1 AND node_id = $2 \
           AND status = 'running' \
           AND queue_publication_generation = $3",
    )
    .bind(run_id)
    .bind(node_id)
    .bind(claim_generation)
    .execute(pool)
    .await?;
    Ok(res.rows_affected())
}

pub async fn get_run_execution(
    pool: &PgPool,
    run_id: &str,
) -> Result<Option<RunExecutionRow>, sqlx::Error> {
    sqlx::query_as::<_, RunExecutionRow>(
        "SELECT status, org_id, workflow_version_id, input_json, replay_mode, parent_link_kind, \
                trace_id \
         FROM runs WHERE id = $1",
    )
    .bind(run_id)
    .fetch_optional(pool)
    .await
}

pub async fn get_run_execution_tx(
    conn: &mut PgConnection,
    run_id: &str,
) -> Result<Option<RunExecutionRow>, sqlx::Error> {
    sqlx::query_as::<_, RunExecutionRow>(
        "SELECT status, org_id, workflow_version_id, input_json, replay_mode, parent_link_kind, \
                trace_id \
         FROM runs WHERE id = $1",
    )
    .bind(run_id)
    .fetch_optional(conn)
    .await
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

pub async fn list_run_nodes_for_context(
    pool: &PgPool,
    run_id: &str,
) -> Result<Vec<RunNodeContextRow>, sqlx::Error> {
    sqlx::query_as::<_, RunNodeContextRow>(
        "SELECT node_id, status, attempts, state_json, error_json FROM run_nodes WHERE run_id = $1",
    )
    .bind(run_id)
    .fetch_all(pool)
    .await
}

pub async fn list_run_nodes_for_context_tx(
    conn: &mut PgConnection,
    run_id: &str,
) -> Result<Vec<RunNodeContextRow>, sqlx::Error> {
    sqlx::query_as::<_, RunNodeContextRow>(
        "SELECT node_id, status, attempts, state_json, error_json FROM run_nodes WHERE run_id = $1",
    )
    .bind(run_id)
    .fetch_all(conn)
    .await
}

pub async fn list_run_node_statuses_tx(
    conn: &mut PgConnection,
    run_id: &str,
) -> Result<Vec<RunNodeStatusRow>, sqlx::Error> {
    sqlx::query_as::<_, RunNodeStatusRow>("SELECT node_id, status FROM run_nodes WHERE run_id = $1")
        .bind(run_id)
        .fetch_all(conn)
        .await
}

pub async fn get_run_node_claim_tx(
    conn: &mut PgConnection,
    run_id: &str,
    node_id: &str,
) -> Result<Option<RunNodeClaimRow>, sqlx::Error> {
    sqlx::query_as::<_, RunNodeClaimRow>(
        "SELECT status, queue_publication_generation FROM run_nodes WHERE run_id = $1 AND node_id = $2",
    )
    .bind(run_id)
    .bind(node_id)
    .fetch_optional(conn)
    .await
}

pub async fn complete_run_node_tx(
    conn: &mut PgConnection,
    run_id: &str,
    node_id: &str,
    claim_generation: i32,
    state_json: &Value,
    finished_at: DateTime<Utc>,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        "UPDATE run_nodes \
         SET status = 'succeeded', state_json = $4, finished_at = $5, heartbeat_at = NULL \
         WHERE run_id = $1 AND node_id = $2 \
           AND status = 'running' \
           AND queue_publication_generation = $3",
    )
    .bind(run_id)
    .bind(node_id)
    .bind(claim_generation)
    .bind(Json(state_json))
    .bind(finished_at)
    .execute(conn)
    .await?;
    Ok(res.rows_affected())
}

pub async fn fail_run_node_tx(
    conn: &mut PgConnection,
    run_id: &str,
    node_id: &str,
    claim_generation: i32,
    error_json: &Value,
    finished_at: DateTime<Utc>,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        "UPDATE run_nodes \
         SET status = 'failed', error_json = $4, finished_at = $5, heartbeat_at = NULL \
         WHERE run_id = $1 AND node_id = $2 \
           AND status = 'running' \
           AND queue_publication_generation = $3",
    )
    .bind(run_id)
    .bind(node_id)
    .bind(claim_generation)
    .bind(Json(error_json))
    .bind(finished_at)
    .execute(conn)
    .await?;
    Ok(res.rows_affected())
}

pub async fn requeue_run_node_for_retry_tx(
    conn: &mut PgConnection,
    run_id: &str,
    node_id: &str,
    claim_generation: i32,
    attempt: i32,
    wake_at: DateTime<Utc>,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        "UPDATE run_nodes \
         SET status = 'queued', attempts = $4, \
             enqueued_at = COALESCE($5, clock_timestamp()), \
             heartbeat_at = NULL, \
             queue_publication_repair_after = $5, \
             queue_publication_generation = queue_publication_generation + 1 \
         WHERE run_id = $1 AND node_id = $2 \
           AND status = 'running' \
           AND queue_publication_generation = $3",
    )
    .bind(run_id)
    .bind(node_id)
    .bind(claim_generation)
    .bind(attempt)
    .bind(wake_at)
    .execute(conn)
    .await?;
    Ok(res.rows_affected())
}

pub async fn mark_run_node_waiting_tx(
    conn: &mut PgConnection,
    run_id: &str,
    node_id: &str,
    claim_generation: i32,
    state_json: &Value,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        "UPDATE run_nodes \
         SET status = 'waiting', state_json = $4, heartbeat_at = NULL \
         WHERE run_id = $1 AND node_id = $2 \
           AND status = 'running' \
           AND queue_publication_generation = $3",
    )
    .bind(run_id)
    .bind(node_id)
    .bind(claim_generation)
    .bind(Json(state_json))
    .execute(conn)
    .await?;
    Ok(res.rows_affected())
}

pub async fn cancel_running_node_tx(
    conn: &mut PgConnection,
    run_id: &str,
    node_id: &str,
    claim_generation: i32,
    finished_at: DateTime<Utc>,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        "UPDATE run_nodes \
         SET status = 'cancelled', finished_at = $4, heartbeat_at = NULL \
         WHERE run_id = $1 AND node_id = $2 \
           AND status = 'running' \
           AND queue_publication_generation = $3",
    )
    .bind(run_id)
    .bind(node_id)
    .bind(claim_generation)
    .bind(finished_at)
    .execute(conn)
    .await?;
    Ok(res.rows_affected())
}

pub async fn skip_run_node_tx(
    conn: &mut PgConnection,
    run_id: &str,
    node_id: &str,
    state_json: &Value,
    finished_at: DateTime<Utc>,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        "UPDATE run_nodes \
         SET status = 'skipped', state_json = $3, finished_at = $4 \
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

pub async fn upsert_wakeup_tx(
    conn: &mut PgConnection,
    run_node_id: &str,
    wake_at: DateTime<Utc>,
    reason: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO run_wakeups (run_node_id, wake_at, reason) \
         VALUES ($1, $2, $3) \
         ON CONFLICT (run_node_id) DO UPDATE SET wake_at = EXCLUDED.wake_at, reason = EXCLUDED.reason",
    )
    .bind(run_node_id)
    .bind(wake_at)
    .bind(reason)
    .execute(conn)
    .await
    .map(|_| ())
}

pub async fn delete_wakeup_tx(
    conn: &mut PgConnection,
    run_node_id: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM run_wakeups WHERE run_node_id = $1")
        .bind(run_node_id)
        .execute(conn)
        .await
        .map(|_| ())
}

pub async fn sweep_due_wakeups(pool: &PgPool) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        "DELETE FROM run_wakeups w \
         WHERE w.wake_at <= now() \
           AND NOT EXISTS ( \
             SELECT 1 FROM run_nodes rn \
             WHERE rn.id = w.run_node_id AND rn.status = 'waiting' \
           )",
    )
    .execute(pool)
    .await?;
    Ok(res.rows_affected())
}

pub async fn list_due_waiting_wakeups(
    pool: &PgPool,
    limit: i64,
) -> Result<Vec<DueWaitingWakeupRow>, sqlx::Error> {
    sqlx::query_as::<_, DueWaitingWakeupRow>(
        "SELECT run_node_id, run_id, node_id, wake_at, reason \
         FROM ( \
           SELECT w.run_node_id, rn.run_id, rn.node_id, w.wake_at, w.reason, \
                  ROW_NUMBER() OVER (PARTITION BY rn.run_id ORDER BY w.wake_at, w.run_node_id) AS run_rank \
           FROM run_wakeups w \
           JOIN run_nodes rn ON rn.id = w.run_node_id \
           JOIN runs r ON r.id = rn.run_id \
           WHERE w.wake_at <= now() \
             AND rn.status = 'waiting' \
             AND r.status = 'running' \
             AND w.reason IN ('wait_until', 'approval_timeout', 'tool_approval_timeout', 'approval_nudge') \
         ) ranked \
         WHERE run_rank = 1 \
         ORDER BY wake_at, run_node_id \
         LIMIT $1",
    )
    .bind(limit)
    .fetch_all(pool)
    .await
}

pub async fn complete_waiting_node_tx(
    conn: &mut PgConnection,
    run_id: &str,
    node_id: &str,
    state_json: &Value,
    finished_at: DateTime<Utc>,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        "UPDATE run_nodes \
         SET status = 'succeeded', state_json = $3, finished_at = $4, heartbeat_at = NULL \
         WHERE run_id = $1 AND node_id = $2 AND status = 'waiting'",
    )
    .bind(run_id)
    .bind(node_id)
    .bind(Json(state_json))
    .bind(finished_at)
    .execute(conn)
    .await?;
    Ok(res.rows_affected())
}

pub async fn fail_waiting_node_tx(
    conn: &mut PgConnection,
    run_id: &str,
    node_id: &str,
    error_json: &Value,
    finished_at: DateTime<Utc>,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        "UPDATE run_nodes \
         SET status = 'failed', error_json = $3, finished_at = $4, heartbeat_at = NULL \
         WHERE run_id = $1 AND node_id = $2 AND status = 'waiting'",
    )
    .bind(run_id)
    .bind(node_id)
    .bind(Json(error_json))
    .bind(finished_at)
    .execute(conn)
    .await?;
    Ok(res.rows_affected())
}

pub async fn update_waiting_node_state_tx(
    conn: &mut PgConnection,
    run_id: &str,
    node_id: &str,
    state_json: &Value,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        "UPDATE run_nodes SET state_json = $3 \
         WHERE run_id = $1 AND node_id = $2 AND status = 'waiting'",
    )
    .bind(run_id)
    .bind(node_id)
    .bind(Json(state_json))
    .execute(conn)
    .await?;
    Ok(res.rows_affected())
}

#[allow(clippy::too_many_arguments)]
pub async fn record_routing_outcome_tx(
    conn: &mut PgConnection,
    id: &str,
    org_id: &str,
    node_id: &str,
    reward: f32,
    success_count: i32,
    failure_count: i32,
    updated_at: DateTime<Utc>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO routing_stats ( \
           id, org_id, node_id, pulls, value, mean_reward, \
           success_count, failure_count, updated_at \
         ) \
         VALUES ($1, $2, $3, 1, $4, $4, $5, $6, $7) \
         ON CONFLICT (org_id, node_id) DO UPDATE SET \
           pulls = routing_stats.pulls + 1, \
           value = routing_stats.value + EXCLUDED.value, \
           mean_reward = (routing_stats.value + EXCLUDED.value) / (routing_stats.pulls + 1), \
           success_count = routing_stats.success_count + EXCLUDED.success_count, \
           failure_count = routing_stats.failure_count + EXCLUDED.failure_count, \
           updated_at = EXCLUDED.updated_at",
    )
    .bind(id)
    .bind(org_id)
    .bind(node_id)
    .bind(reward)
    .bind(success_count)
    .bind(failure_count)
    .bind(updated_at)
    .execute(conn)
    .await
    .map(|_| ())
}

pub async fn list_routing_stats_for_nodes(
    pool: &PgPool,
    org_id: &str,
    node_ids: &[String],
) -> Result<Vec<RoutingStatRow>, sqlx::Error> {
    if node_ids.is_empty() {
        return Ok(Vec::new());
    }
    sqlx::query_as::<_, RoutingStatRow>(
        "SELECT node_id, mean_reward FROM routing_stats WHERE org_id = $1 AND node_id = ANY($2::text[])",
    )
    .bind(org_id)
    .bind(node_ids)
    .fetch_all(pool)
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn insert_dead_letter_tx(
    conn: &mut PgConnection,
    id: &str,
    org_id: &str,
    run_id: &str,
    node_id: &str,
    attempt: i32,
    workflow_json: &Value,
    node_json: &Value,
    error_json: &Value,
    replay_mode: Option<&str>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO dead_letters (id, org_id, run_id, node_id, attempt, workflow_json, node_json, error_json, replay_mode) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
    )
    .bind(id)
    .bind(org_id)
    .bind(run_id)
    .bind(node_id)
    .bind(attempt)
    .bind(Json(workflow_json))
    .bind(Json(node_json))
    .bind(Json(error_json))
    .bind(replay_mode)
    .execute(conn)
    .await
    .map(|_| ())
}

#[allow(clippy::too_many_arguments)]
pub async fn insert_recovery_item_tx(
    conn: &mut PgConnection,
    id: &str,
    org_id: &str,
    dead_letter_id: &str,
    workflow_id: Option<&str>,
    severity: &str,
    sla_target_at: DateTime<Utc>,
    error_signature: &str,
    created_by: &str,
) -> Result<u64, sqlx::Error> {
    sqlx::query(
        "INSERT INTO recovery_items (id, org_id, dead_letter_id, workflow_id, severity, status, sla_target_at, error_signature, created_by) \
         VALUES ($1, $2, $3, $4, $5, 'open', $6, $7, $8) \
         ON CONFLICT (org_id, dead_letter_id) DO NOTHING",
    )
    .bind(id)
    .bind(org_id)
    .bind(dead_letter_id)
    .bind(workflow_id)
    .bind(severity)
    .bind(sla_target_at)
    .bind(error_signature)
    .bind(created_by)
    .execute(conn)
    .await
    .map(|r| r.rows_affected())
}

pub async fn get_workflow_severity_default_tx(
    conn: &mut PgConnection,
    org_id: &str,
    workflow_id: &str,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar::<_, Option<String>>(
        "SELECT severity_default FROM workflow_metadata WHERE org_id = $1 AND workflow_id = $2",
    )
    .bind(org_id)
    .bind(workflow_id)
    .fetch_optional(conn)
    .await
    .map(Option::flatten)
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct DebounceRecoveryItemRow {
    pub id: String,
    pub dead_letter_id: String,
}

pub async fn find_open_recovery_item_for_debounce_tx(
    conn: &mut PgConnection,
    org_id: &str,
    workflow_id: &str,
    error_signature: &str,
    not_before: DateTime<Utc>,
) -> Result<Option<DebounceRecoveryItemRow>, sqlx::Error> {
    sqlx::query_as::<_, DebounceRecoveryItemRow>(
        "SELECT id, dead_letter_id FROM recovery_items \
         WHERE org_id = $1 AND workflow_id = $2 AND error_signature = $3 \
           AND status <> 'resolved' AND last_occurred_at >= $4 \
         ORDER BY last_occurred_at DESC \
         LIMIT 1",
    )
    .bind(org_id)
    .bind(workflow_id)
    .bind(error_signature)
    .bind(not_before)
    .fetch_optional(conn)
    .await
}

pub async fn insert_recovery_item_child_tx(
    conn: &mut PgConnection,
    id: &str,
    org_id: &str,
    recovery_item_id: &str,
    dead_letter_id: &str,
) -> Result<u64, sqlx::Error> {
    sqlx::query(
        "INSERT INTO recovery_item_children (id, org_id, recovery_item_id, dead_letter_id, occurred_at) \
         VALUES ($1, $2, $3, $4, now()) \
         ON CONFLICT (recovery_item_id, dead_letter_id) DO NOTHING",
    )
    .bind(id)
    .bind(org_id)
    .bind(recovery_item_id)
    .bind(dead_letter_id)
    .execute(conn)
    .await
    .map(|r| r.rows_affected())
}

pub async fn bump_recovery_item_occurrence_tx(
    conn: &mut PgConnection,
    org_id: &str,
    id: &str,
) -> Result<i32, sqlx::Error> {
    sqlx::query_scalar::<_, i32>(
        "UPDATE recovery_items \
         SET occurrence_count = occurrence_count + 1, last_occurred_at = now(), updated_at = now() \
         WHERE org_id = $1 AND id = $2 \
         RETURNING occurrence_count",
    )
    .bind(org_id)
    .bind(id)
    .fetch_one(conn)
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn insert_semantic_recovery_case_tx(
    conn: &mut PgConnection,
    id: &str,
    org_id: &str,
    run_id: &str,
    workflow_id: Option<&str>,
    workflow_version_id: &str,
    detector_id: &str,
    source_node_id: &str,
    detector_kind: &str,
    action: &str,
    message: &str,
    details_json: &Value,
    state: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO recovery_cases ( \
           id, org_id, run_id, workflow_id, workflow_version_id, source, \
           detector_id, source_node_id, detector_kind, action, message, details_json, state \
         ) \
         VALUES ($1, $2, $3, $4, $5, 'semantic_violation', $6, $7, $8, $9, $10, $11, $12) \
         ON CONFLICT (id) DO NOTHING",
    )
    .bind(id)
    .bind(org_id)
    .bind(run_id)
    .bind(workflow_id)
    .bind(workflow_version_id)
    .bind(detector_id)
    .bind(source_node_id)
    .bind(detector_kind)
    .bind(action)
    .bind(message)
    .bind(Json(details_json))
    .bind(state)
    .execute(conn)
    .await
    .map(|_| ())
}

pub async fn insert_semantic_containment_transition_tx(
    conn: &mut PgConnection,
    id: &str,
    org_id: &str,
    case_id: &str,
    evidence_json: &Value,
    occurred_at: DateTime<Utc>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO recovery_case_transitions ( \
           id, org_id, case_id, from_state, to_state, actor_kind, evidence_json, occurred_at \
         ) \
         VALUES ($1, $2, $3, 'detected', 'contained', 'system', $4, $5) \
         ON CONFLICT (id) DO NOTHING",
    )
    .bind(id)
    .bind(org_id)
    .bind(case_id)
    .bind(Json(evidence_json))
    .bind(occurred_at)
    .execute(conn)
    .await
    .map(|_| ())
}

pub async fn count_run_semantic_cases_tx(
    conn: &mut PgConnection,
    org_id: &str,
    run_id: &str,
) -> Result<SemanticCaseCountRow, sqlx::Error> {
    sqlx::query_as::<_, SemanticCaseCountRow>(
        "SELECT count(*)::bigint AS total, \
                count(*) FILTER ( \
                  WHERE action = 'quarantine' \
                    AND state NOT IN ( \
                      'publishing', 'monitoring', \
                      'verified_recovered', 'recurred', 'accepted_loss', 'abandoned' \
                    ) \
                )::bigint AS open_quarantines \
         FROM recovery_cases \
         WHERE org_id = $1 AND run_id = $2 AND source = 'semantic_violation'",
    )
    .bind(org_id)
    .bind(run_id)
    .fetch_one(conn)
    .await
}

pub async fn set_run_semantic_outcome_tx(
    conn: &mut PgConnection,
    run_id: &str,
    quarantine: bool,
    outcome_status: &str,
    violation_count: i32,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE runs \
         SET status = CASE WHEN $2 AND status = 'running' THEN 'waiting' ELSE status END, \
             outcome_status = $3, \
             semantic_violation_count = $4 \
         WHERE id = $1",
    )
    .bind(run_id)
    .bind(quarantine)
    .bind(outcome_status)
    .bind(violation_count)
    .execute(conn)
    .await
    .map(|_| ())
}

pub async fn retire_tool_approvals_tx(
    conn: &mut PgConnection,
    run_id: &str,
    node_id: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE tool_approval_requests \
         SET consumed_at = now(), \
             status = CASE WHEN status = 'pending' THEN 'expired' ELSE status END \
         WHERE run_id = $1 AND node_id = $2 AND consumed_at IS NULL",
    )
    .bind(run_id)
    .bind(node_id)
    .execute(conn)
    .await
    .map(|_| ())
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct LiveToolApprovalRow {
    pub id: String,
    pub org_id: String,
    pub run_id: String,
    pub node_id: String,
    pub tool: String,
}

pub async fn get_live_tool_approval_tx(
    conn: &mut PgConnection,
    run_id: &str,
    node_id: &str,
) -> Result<Option<LiveToolApprovalRow>, sqlx::Error> {
    sqlx::query_as::<_, LiveToolApprovalRow>(
        "SELECT id, org_id, run_id, node_id, tool \
         FROM tool_approval_requests \
         WHERE run_id = $1 AND node_id = $2 AND consumed_at IS NULL \
         ORDER BY created_at DESC \
         LIMIT 1",
    )
    .bind(run_id)
    .bind(node_id)
    .fetch_optional(conn)
    .await
}

pub async fn expire_tool_approval_tx(
    conn: &mut PgConnection,
    approval_id: &str,
) -> Result<u64, sqlx::Error> {
    sqlx::query(
        "UPDATE tool_approval_requests \
         SET status = 'expired' \
         WHERE id = $1 AND status = 'pending' AND consumed_at IS NULL",
    )
    .bind(approval_id)
    .execute(conn)
    .await
    .map(|r| r.rows_affected())
}

pub async fn release_claimed_node_to_queued(
    pool: &PgPool,
    run_id: &str,
    node_id: &str,
    attempt: i32,
    claim_generation: i32,
) -> Result<u64, sqlx::Error> {
    sqlx::query(
        "UPDATE run_nodes \
         SET status = 'queued', \
             started_at = NULL, \
             enqueued_at = clock_timestamp(), \
             queue_publication_repair_after = clock_timestamp(), \
             queue_publication_generation = queue_publication_generation + 1 \
         WHERE run_id = $1 AND node_id = $2 AND status = 'running' \
           AND attempts = $3 AND queue_publication_generation = $4",
    )
    .bind(run_id)
    .bind(node_id)
    .bind(attempt)
    .bind(claim_generation)
    .execute(pool)
    .await
    .map(|r| r.rows_affected())
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct BeginLoopExecutionRow {
    pub confirm_changed_inputs: bool,
    pub confirm_unknown_items: bool,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct RunLoopItemRow {
    pub item_index: i32,
    pub tool: String,
    pub input_hash: String,
    pub status: String,
    pub result_json: Option<Json<Box<RawValue>>>,
    pub result_truncated: bool,
}

#[allow(clippy::too_many_arguments)]
pub async fn begin_run_loop_execution_tx(
    conn: &mut PgConnection,
    org_id: &str,
    run_id: &str,
    node_id: &str,
    claim_generation: i32,
    execution_id: &str,
    item_count: i32,
    config_digest: &str,
) -> Result<Option<BeginLoopExecutionRow>, sqlx::Error> {
    sqlx::query_as::<_, BeginLoopExecutionRow>(
        "WITH prev AS ( \
           SELECT p.id AS prev_id, \
                  p.loop_replay_confirm_inputs AS prev_confirm_inputs, \
                  p.loop_replay_confirm_unknown AS prev_confirm_unknown \
           FROM run_nodes p \
           WHERE p.org_id = $1 \
             AND p.run_id = $2 \
             AND p.node_id = $3 \
             AND p.status = 'running' \
             AND p.queue_publication_generation = $4 \
           FOR UPDATE \
         ) \
         UPDATE run_nodes rn \
         SET loop_execution_id = $5, \
             loop_item_count = $6, \
             loop_config_digest = CASE WHEN EXISTS ( \
               SELECT 1 FROM run_loop_items rli \
               WHERE rli.org_id = rn.org_id AND rli.run_id = rn.run_id AND rli.node_id = rn.node_id \
                 AND rli.status = 'succeeded' \
             ) THEN rn.loop_config_digest ELSE $7 END, \
             loop_replay_confirm_inputs = false, \
             loop_replay_confirm_unknown = false \
         FROM prev \
         WHERE rn.id = prev.prev_id \
         RETURNING prev.prev_confirm_inputs AS confirm_changed_inputs, \
                   prev.prev_confirm_unknown AS confirm_unknown_items",
    )
    .bind(org_id)
    .bind(run_id)
    .bind(node_id)
    .bind(claim_generation)
    .bind(execution_id)
    .bind(item_count)
    .bind(config_digest)
    .fetch_optional(conn)
    .await
}

pub async fn promote_in_flight_loop_items_to_unknown_tx(
    conn: &mut PgConnection,
    org_id: &str,
    run_id: &str,
    node_id: &str,
    execution_id: &str,
) -> Result<u64, sqlx::Error> {
    sqlx::query(
        "UPDATE run_loop_items \
         SET status = 'unknown', \
             execution_id = $4, \
             updated_at = now() \
         WHERE org_id = $1 \
           AND run_id = $2 \
           AND node_id = $3 \
           AND status = 'in_flight'",
    )
    .bind(org_id)
    .bind(run_id)
    .bind(node_id)
    .bind(execution_id)
    .execute(conn)
    .await
    .map(|r| r.rows_affected())
}

pub async fn list_run_loop_items(
    pool: &PgPool,
    org_id: &str,
    run_id: &str,
    node_id: &str,
) -> Result<Vec<RunLoopItemRow>, sqlx::Error> {
    sqlx::query_as::<_, RunLoopItemRow>(
        "SELECT item_index, tool, input_hash, status, result_json, result_truncated \
         FROM run_loop_items \
         WHERE org_id = $1 AND run_id = $2 AND node_id = $3 \
         ORDER BY item_index ASC",
    )
    .bind(org_id)
    .bind(run_id)
    .bind(node_id)
    .fetch_all(pool)
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn mark_run_loop_item_in_flight(
    pool: &PgPool,
    org_id: &str,
    run_id: &str,
    node_id: &str,
    item_index: i32,
    tool: &str,
    input_hash: &str,
    execution_id: &str,
) -> Result<u64, sqlx::Error> {
    sqlx::query(
        "WITH guard AS ( \
           SELECT 1 FROM run_nodes rn \
           WHERE rn.org_id = $1 \
             AND rn.run_id = $2 \
             AND rn.node_id = $3 \
             AND rn.loop_execution_id = $7 \
           FOR SHARE \
         ) \
         INSERT INTO run_loop_items ( \
           run_id, node_id, item_index, org_id, tool, input_hash, status, execution_id \
         ) \
         SELECT $2, $3, $4, $1, $5, $6, 'in_flight', $7 \
         FROM guard \
         ON CONFLICT (run_id, node_id, item_index) DO UPDATE \
         SET tool = EXCLUDED.tool, \
             input_hash = EXCLUDED.input_hash, \
             status = 'in_flight', \
             execution_id = EXCLUDED.execution_id, \
             result_json = NULL, \
             result_truncated = false, \
             updated_at = now()",
    )
    .bind(org_id)
    .bind(run_id)
    .bind(node_id)
    .bind(item_index)
    .bind(tool)
    .bind(input_hash)
    .bind(execution_id)
    .execute(pool)
    .await
    .map(|r| r.rows_affected())
}

#[allow(clippy::too_many_arguments)]
pub async fn save_run_loop_item_outcome(
    pool: &PgPool,
    org_id: &str,
    run_id: &str,
    node_id: &str,
    item_index: i32,
    execution_id: &str,
    status: &str,
    result_json: Option<&Value>,
    result_truncated: bool,
) -> Result<u64, sqlx::Error> {
    sqlx::query(
        "UPDATE run_loop_items \
         SET status = $6, \
             result_json = $7, \
             result_truncated = $8, \
             updated_at = now() \
         WHERE org_id = $1 \
           AND run_id = $2 \
           AND node_id = $3 \
           AND item_index = $4 \
           AND execution_id = $5 \
           AND status = 'in_flight'",
    )
    .bind(org_id)
    .bind(run_id)
    .bind(node_id)
    .bind(item_index)
    .bind(execution_id)
    .bind(status)
    .bind(result_json.map(Json))
    .bind(result_truncated)
    .execute(pool)
    .await
    .map(|r| r.rows_affected())
}

pub async fn settle_run_loop_replay(
    pool: &PgPool,
    org_id: &str,
    run_id: &str,
    node_id: &str,
    execution_id: &str,
    config_digest: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "WITH settled AS ( \
           UPDATE run_nodes rn \
           SET loop_config_digest = $5 \
           WHERE rn.org_id = $1 \
             AND rn.run_id = $2 \
             AND rn.node_id = $3 \
             AND rn.loop_execution_id = $4 \
           RETURNING rn.org_id, rn.run_id, rn.node_id, rn.loop_item_count \
         ) \
         DELETE FROM run_loop_items rli \
         USING settled s \
         WHERE rli.org_id = s.org_id AND rli.run_id = s.run_id AND rli.node_id = s.node_id \
           AND rli.item_index >= s.loop_item_count",
    )
    .bind(org_id)
    .bind(run_id)
    .bind(node_id)
    .bind(execution_id)
    .bind(config_digest)
    .execute(pool)
    .await
    .map(|_| ())
}

pub async fn get_run_parent_link(
    pool: &PgPool,
    run_id: &str,
) -> Result<Option<RunParentLinkRow>, sqlx::Error> {
    sqlx::query_as::<_, RunParentLinkRow>(
        "SELECT parent_run_id, parent_node_id, parent_link_kind, replay_mode FROM runs WHERE id = $1",
    )
    .bind(run_id)
    .fetch_optional(pool)
    .await
}

pub async fn upsert_worker_heartbeat(
    pool: &PgPool,
    instance_id: &str,
    worker_concurrency: i32,
    build_commit: Option<&str>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO worker_instances (instance_id, worker_concurrency, build_commit, started_at, last_seen_at) \
         VALUES ($1, $2, $3, now(), now()) \
         ON CONFLICT (instance_id) DO UPDATE SET \
           worker_concurrency = EXCLUDED.worker_concurrency, \
           build_commit = EXCLUDED.build_commit, \
           last_seen_at = now()",
    )
    .bind(instance_id)
    .bind(worker_concurrency)
    .bind(build_commit)
    .execute(pool)
    .await
    .map(|_| ())
}
