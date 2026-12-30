//! Retention queries: every delete is bounded, scoped to its organization and
//! honors legal holds.

use chrono::{DateTime, Utc};
use serde_json::value::RawValue;
use sqlx::types::Json;
use sqlx::{FromRow, PgConnection, PgPool};

#[derive(Debug, FromRow)]
pub struct RetentionConfigRow {
    pub org_id: String,
    pub key: String,
    pub value_json: Json<serde_json::Value>,
}

pub async fn list_retention_config_rows(
    pool: &PgPool,
) -> Result<Vec<RetentionConfigRow>, sqlx::Error> {
    sqlx::query_as("SELECT org_id, key, value_json FROM org_configs WHERE key LIKE 'retention.%'")
        .fetch_all(pool)
        .await
}

#[derive(Debug, FromRow)]
pub struct ExpiredRunEvent {
    pub id: String,
    pub run_id: String,
    pub node_id: Option<String>,
    #[sqlx(rename = "type")]
    pub event_type: String,
    pub payload: Option<Json<Box<RawValue>>>,
    pub created_at: Option<DateTime<Utc>>,
    pub seq: i64,
    pub actor: String,
}

#[derive(Debug, FromRow)]
pub struct ClaimedStoredObject {
    pub id: String,
    pub org_id: String,
    pub root_run_id: Option<String>,
    pub object_key: String,
    pub location: String,
    pub orphaned: bool,
    pub reachable: bool,
}

/// Organizations with rows old enough that some window could have expired.
pub async fn list_orgs_with_retainable_data(pool: &PgPool) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(
        "WITH RECURSIVE run_orgs AS ( \
           SELECT min(org_id) AS org_id FROM runs \
           UNION ALL \
           SELECT (SELECT min(r.org_id) FROM runs r WHERE r.org_id > run_orgs.org_id) \
           FROM run_orgs WHERE run_orgs.org_id IS NOT NULL \
         ), audit_orgs AS ( \
           SELECT min(org_id) AS org_id FROM audit_logs \
           UNION ALL \
           SELECT (SELECT min(a.org_id) FROM audit_logs a WHERE a.org_id > audit_orgs.org_id) \
           FROM audit_orgs WHERE audit_orgs.org_id IS NOT NULL \
         ), usage_orgs AS ( \
           SELECT min(org_id) AS org_id FROM usage_events \
           UNION ALL \
           SELECT (SELECT min(u.org_id) FROM usage_events u WHERE u.org_id > usage_orgs.org_id) \
           FROM usage_orgs WHERE usage_orgs.org_id IS NOT NULL \
         ), trigger_orgs AS ( \
           SELECT min(org_id) AS org_id FROM trigger_events \
           WHERE run_id IS NULL AND status NOT IN ('buffered', 'backfilling') \
           UNION ALL \
           SELECT ( \
             SELECT min(te.org_id) FROM trigger_events te \
             WHERE te.run_id IS NULL AND te.status NOT IN ('buffered', 'backfilling') \
               AND te.org_id > trigger_orgs.org_id \
           ) \
           FROM trigger_orgs WHERE trigger_orgs.org_id IS NOT NULL \
         ), dead_letter_orgs AS ( \
           SELECT min(org_id) AS org_id FROM dead_letters \
           WHERE status IN ('replayed', 'resolved') \
           UNION ALL \
           SELECT ( \
             SELECT min(dl.org_id) FROM dead_letters dl \
             WHERE dl.status IN ('replayed', 'resolved') \
               AND dl.org_id > dead_letter_orgs.org_id \
           ) \
           FROM dead_letter_orgs WHERE dead_letter_orgs.org_id IS NOT NULL \
         ), recovery_feedback_orgs AS ( \
           SELECT min(org_id) AS org_id FROM recovery_feedback \
           UNION ALL \
           SELECT (SELECT min(rf.org_id) FROM recovery_feedback rf WHERE rf.org_id > recovery_feedback_orgs.org_id) \
           FROM recovery_feedback_orgs WHERE recovery_feedback_orgs.org_id IS NOT NULL \
         ), memory_orgs AS ( \
           SELECT min(org_id) AS org_id FROM memory_entries \
           UNION ALL \
           SELECT (SELECT min(m.org_id) FROM memory_entries m WHERE m.org_id > memory_orgs.org_id) \
           FROM memory_orgs WHERE memory_orgs.org_id IS NOT NULL \
         ) \
         SELECT org_id::text AS org_id FROM run_orgs \
         WHERE org_id IS NOT NULL \
           AND ( \
             EXISTS ( \
               SELECT 1 FROM runs r \
               JOIN run_events re ON re.run_id = r.id \
               WHERE r.org_id = run_orgs.org_id AND re.created_at < now() - interval '7 days' \
               ORDER BY r.created_at LIMIT 1) \
             OR EXISTS ( \
               SELECT 1 FROM runs r \
               WHERE r.org_id = run_orgs.org_id \
                 AND r.status IN ('succeeded', 'failed', 'cancelled', 'timed_out') \
                 AND r.created_at < now() - interval '30 days' \
               LIMIT 1) \
           ) \
         UNION \
         SELECT org_id::text FROM trigger_orgs \
         WHERE org_id IS NOT NULL \
           AND EXISTS ( \
             SELECT 1 FROM trigger_events te \
             WHERE te.org_id = trigger_orgs.org_id \
               AND te.run_id IS NULL \
               AND te.status NOT IN ('buffered', 'backfilling') \
               AND te.created_at < now() - interval '30 days' \
           ) \
         UNION \
         SELECT org_id::text FROM dead_letter_orgs \
         WHERE org_id IS NOT NULL \
           AND EXISTS ( \
             SELECT 1 FROM dead_letters dl \
             WHERE dl.org_id = dead_letter_orgs.org_id \
               AND dl.status IN ('replayed', 'resolved') \
               AND dl.created_at < now() - interval '30 days' \
           ) \
         UNION \
         SELECT org_id::text FROM audit_orgs \
         WHERE org_id IS NOT NULL \
           AND EXISTS (SELECT 1 FROM audit_logs a WHERE a.org_id = audit_orgs.org_id AND a.created_at < now() - interval '30 days') \
         UNION \
         SELECT org_id::text FROM usage_orgs \
         WHERE org_id IS NOT NULL \
           AND EXISTS (SELECT 1 FROM usage_events u WHERE u.org_id = usage_orgs.org_id AND u.created_at < now() - interval '30 days') \
         UNION \
         SELECT org_id::text FROM recovery_feedback_orgs \
         WHERE org_id IS NOT NULL \
           AND EXISTS ( \
             SELECT 1 FROM recovery_feedback rf \
             WHERE rf.org_id = recovery_feedback_orgs.org_id \
               AND rf.created_at < now() - interval '30 days' \
               AND (rf.hold_until IS NULL OR rf.hold_until <= now()) \
           ) \
         UNION \
         SELECT org_id::text FROM memory_orgs \
         WHERE org_id IS NOT NULL \
           AND ( \
             EXISTS ( \
               SELECT 1 FROM memory_entries m \
               WHERE m.org_id = memory_orgs.org_id \
                 AND m.created_at < now() - interval '7 days' \
                 AND (m.hold_until IS NULL OR m.hold_until <= now()) \
             ) \
             OR EXISTS ( \
               SELECT 1 FROM memory_entries m \
               WHERE m.org_id = memory_orgs.org_id \
                 AND m.retain_until <= now() \
                 AND (m.hold_until IS NULL OR m.hold_until <= now()) \
             ) \
           )",
    )
    .fetch_all(pool)
    .await
}

pub async fn delete_expired_run_events(
    pool: &PgPool,
    target_org: &str,
    cutoff: DateTime<Utc>,
    batch_size: i64,
) -> Result<u64, sqlx::Error> {
    sqlx::query(
        "DELETE FROM run_events WHERE id IN ( \
           SELECT re.id FROM run_events re \
           JOIN runs r ON r.id = re.run_id \
           WHERE r.org_id = $1::text \
             AND re.created_at < $2::timestamptz \
             AND (re.hold_until IS NULL OR re.hold_until <= now()) \
           LIMIT $3)",
    )
    .bind(target_org)
    .bind(cutoff)
    .bind(batch_size)
    .execute(pool)
    .await
    .map(|done| done.rows_affected())
}

pub async fn select_expired_run_events(
    pool: &PgPool,
    target_org: &str,
    cutoff: DateTime<Utc>,
    batch_size: i64,
) -> Result<Vec<ExpiredRunEvent>, sqlx::Error> {
    sqlx::query_as(
        "SELECT re.id, re.run_id, re.node_id, re.type, re.payload, re.created_at, re.seq, re.actor \
         FROM run_events re \
         JOIN runs r ON r.id = re.run_id \
         WHERE r.org_id = $1::text \
           AND re.created_at < $2::timestamptz \
           AND (re.hold_until IS NULL OR re.hold_until <= now()) \
         ORDER BY re.created_at, re.id \
         LIMIT $3",
    )
    .bind(target_org)
    .bind(cutoff)
    .bind(batch_size)
    .fetch_all(pool)
    .await
}

pub async fn delete_run_events_by_id(pool: &PgPool, ids: &[String]) -> Result<u64, sqlx::Error> {
    sqlx::query("DELETE FROM run_events WHERE id = ANY($1::text[])")
        .bind(ids)
        .execute(pool)
        .await
        .map(|done| done.rows_affected())
}

pub async fn delete_expired_audit_logs(
    pool: &PgPool,
    target_org: &str,
    cutoff: DateTime<Utc>,
    batch_size: i64,
) -> Result<u64, sqlx::Error> {
    sqlx::query(
        "DELETE FROM audit_logs WHERE id IN ( \
           SELECT a.id FROM audit_logs a \
           WHERE a.org_id = $1::text \
             AND a.created_at < $2::timestamptz \
             AND (a.hold_until IS NULL OR a.hold_until <= now()) \
           LIMIT $3)",
    )
    .bind(target_org)
    .bind(cutoff)
    .bind(batch_size)
    .execute(pool)
    .await
    .map(|done| done.rows_affected())
}

/// The monthly AI budget sums these rows, so the current month outlives any window.
pub async fn delete_expired_usage_events(
    pool: &PgPool,
    target_org: &str,
    cutoff: DateTime<Utc>,
    batch_size: i64,
) -> Result<u64, sqlx::Error> {
    sqlx::query(
        "DELETE FROM usage_events WHERE id IN ( \
           SELECT u.id FROM usage_events u \
           WHERE u.org_id = $1::text \
             AND u.created_at < least($2::timestamptz, date_trunc('month', now())) \
             AND (u.hold_until IS NULL OR u.hold_until <= now()) \
           LIMIT $3)",
    )
    .bind(target_org)
    .bind(cutoff)
    .bind(batch_size)
    .execute(pool)
    .await
    .map(|done| done.rows_affected())
}

/// Open dead letters never age out.
pub async fn delete_expired_dead_letters(
    pool: &PgPool,
    target_org: &str,
    cutoff: DateTime<Utc>,
    batch_size: i64,
) -> Result<u64, sqlx::Error> {
    sqlx::query(
        "DELETE FROM dead_letters WHERE id IN ( \
           SELECT id FROM dead_letters \
           WHERE org_id = $1::text \
             AND status IN ('replayed', 'resolved') \
             AND created_at < $2::timestamptz \
           LIMIT $3)",
    )
    .bind(target_org)
    .bind(cutoff)
    .bind(batch_size)
    .execute(pool)
    .await
    .map(|done| done.rows_affected())
}

/// Locks only: a start from one of these runs holds a key-share lock, so its run
/// is skipped.
pub async fn lock_expired_runs(
    conn: &mut PgConnection,
    target_org: &str,
    cutoff: DateTime<Utc>,
    protect_unarchived_events: bool,
    events_cutoff: DateTime<Utc>,
    batch_size: i64,
) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT r.id \
         FROM runs r \
         WHERE r.org_id = $1::text \
           AND r.status IN ('succeeded', 'failed', 'cancelled', 'timed_out') \
           AND r.created_at < $2::timestamptz \
           AND NOT EXISTS ( \
             SELECT 1 FROM run_events re \
             WHERE re.run_id = r.id \
               AND ( \
                 $3::boolean \
                 OR re.created_at >= $4::timestamptz \
                 OR (re.hold_until IS NOT NULL AND re.hold_until > now()) \
               ) \
           ) \
           AND NOT EXISTS ( \
             SELECT 1 FROM dead_letters dl \
             WHERE dl.org_id = r.org_id AND dl.run_id = r.id \
           ) \
           AND NOT EXISTS ( \
             SELECT 1 FROM recovery_cases rc \
             WHERE rc.org_id = r.org_id AND rc.run_id = r.id \
               AND rc.state NOT IN ('verified_recovered', 'recurred', 'accepted_loss', 'abandoned') \
           ) \
           AND NOT EXISTS ( \
             SELECT 1 FROM auto_healing_runs ahr \
             WHERE ahr.validation_run_id = r.id AND ahr.status = 'validating' \
           ) \
           AND NOT EXISTS ( \
             SELECT 1 FROM runs child \
             WHERE child.parent_run_id = r.id \
           ) \
         ORDER BY r.created_at, r.id \
         LIMIT $5 \
         FOR UPDATE OF r SKIP LOCKED",
    )
    .bind(target_org)
    .bind(cutoff)
    .bind(protect_unarchived_events)
    .bind(events_cutoff)
    .bind(batch_size)
    .fetch_all(&mut *conn)
    .await
}

/// Needs the locks above, and its new snapshot shows a child that committed just
/// before them. The files become due, but never within a day of their upload: a
/// redelivery stores its file before it inserts the event.
pub async fn delete_locked_runs(
    conn: &mut PgConnection,
    target_org: &str,
    ids: &[String],
) -> Result<u64, sqlx::Error> {
    sqlx::query(
        "WITH expired AS ( \
           SELECT r.id FROM runs r \
           WHERE r.org_id = $1::text AND r.id = ANY($2::text[]) \
             AND NOT EXISTS (SELECT 1 FROM runs child WHERE child.parent_run_id = r.id) \
         ), \
         del_nodes AS (DELETE FROM run_nodes WHERE run_id IN (SELECT id FROM expired) RETURNING id), \
         del_loop_items AS (DELETE FROM run_loop_items WHERE run_id IN (SELECT id FROM expired)), \
         del_wakeups AS (DELETE FROM run_wakeups WHERE run_node_id IN (SELECT id FROM del_nodes)), \
         del_seq AS (DELETE FROM run_event_sequences WHERE run_id IN (SELECT id FROM expired)), \
         del_events AS (DELETE FROM run_events WHERE run_id IN (SELECT id FROM expired)), \
         del_idem AS (DELETE FROM run_start_idempotency WHERE org_id = $1::text AND run_id IN (SELECT id FROM expired)), \
         del_triggers AS (DELETE FROM trigger_events WHERE org_id = $1::text AND run_id IN (SELECT id FROM expired) RETURNING id), \
         due_run_objects AS ( \
           UPDATE stored_objects SET check_after = GREATEST(now(), stored_at + interval '1 day') \
           WHERE org_id = $1::text AND root_run_id IS NOT NULL AND root_run_id IN (SELECT id FROM expired) \
         ), \
         due_event_objects AS ( \
           UPDATE stored_objects SET check_after = GREATEST(now(), stored_at + interval '1 day') \
           WHERE org_id = $1::text AND trigger_event_id IS NOT NULL AND trigger_event_id IN (SELECT id FROM del_triggers) \
         ), \
         del_actors AS (DELETE FROM run_actors WHERE run_id IN (SELECT id FROM expired)), \
         del_memory_jobs AS (DELETE FROM run_summary_memory_jobs WHERE org_id = $1::text AND run_id IN (SELECT id FROM expired)), \
         del_approvals AS (DELETE FROM tool_approval_requests WHERE org_id = $1::text AND run_id IN (SELECT id FROM expired)), \
         del_rollout_outcomes AS (DELETE FROM workflow_rollout_outcomes WHERE org_id = $1::text AND run_id IN (SELECT id FROM expired)) \
         DELETE FROM runs WHERE id IN (SELECT id FROM expired)",
    )
    .bind(target_org)
    .bind(ids)
    .execute(&mut *conn)
    .await
    .map(|done| done.rows_affected())
}

/// The row lock rechecks the conditions, so an event that a redelivery is starting
/// keeps its row and its files.
pub async fn delete_expired_orphan_trigger_events(
    pool: &PgPool,
    target_org: &str,
    cutoff: DateTime<Utc>,
    batch_size: i64,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "WITH expired AS ( \
           SELECT te.id FROM trigger_events te \
           WHERE te.org_id = $1::text \
             AND te.run_id IS NULL \
             AND te.status NOT IN ('buffered', 'backfilling') \
             AND te.created_at < $2::timestamptz \
           ORDER BY te.created_at, te.id \
           LIMIT $3 \
           FOR UPDATE SKIP LOCKED \
         ), \
         deleted AS (DELETE FROM trigger_events WHERE id IN (SELECT id FROM expired) RETURNING id), \
         due_objects AS ( \
           UPDATE stored_objects SET check_after = GREATEST(now(), stored_at + interval '1 day') \
           WHERE org_id = $1::text AND trigger_event_id IS NOT NULL AND trigger_event_id IN (SELECT id FROM deleted) \
         ) \
         SELECT count(*) FROM deleted",
    )
    .bind(target_org)
    .bind(cutoff)
    .bind(batch_size)
    .fetch_one(pool)
    .await
}

pub async fn delete_expired_trigger_resource_dedupes(
    pool: &PgPool,
    target_org: &str,
    cutoff: DateTime<Utc>,
    batch_size: i64,
) -> Result<u64, sqlx::Error> {
    sqlx::query(
        "DELETE FROM trigger_resource_dedupes WHERE (org_id, workflow_id, node_id, resource_key_hash) IN ( \
           SELECT d.org_id, d.workflow_id, d.node_id, d.resource_key_hash FROM trigger_resource_dedupes d \
           WHERE d.org_id = $1::text \
             AND d.expires_at < $2::timestamptz \
           ORDER BY d.expires_at \
           LIMIT $3 \
         )",
    )
    .bind(target_org)
    .bind(cutoff)
    .bind(batch_size)
    .execute(pool)
    .await
    .map(|done| done.rows_affected())
}

pub async fn delete_expired_recovery_feedback(
    pool: &PgPool,
    target_org: &str,
    cutoff: DateTime<Utc>,
    batch_size: i64,
) -> Result<u64, sqlx::Error> {
    sqlx::query(
        "WITH expired AS ( \
           SELECT rf.id \
           FROM recovery_feedback rf \
           WHERE rf.org_id = $1::text \
             AND rf.created_at < $2::timestamptz \
             AND (rf.hold_until IS NULL OR rf.hold_until <= now()) \
           ORDER BY rf.created_at, rf.id \
           LIMIT $3 \
           FOR UPDATE SKIP LOCKED \
         ) \
         DELETE FROM recovery_feedback rf \
         USING expired \
         WHERE rf.id = expired.id",
    )
    .bind(target_org)
    .bind(cutoff)
    .bind(batch_size)
    .execute(pool)
    .await
    .map(|done| done.rows_affected())
}

/// Without a cutoff only the deadline of each entry counts.
pub async fn delete_expired_memory_entries(
    pool: &PgPool,
    target_org: &str,
    cutoff: Option<DateTime<Utc>>,
    batch_size: i64,
) -> Result<u64, sqlx::Error> {
    sqlx::query(
        "WITH expired AS ( \
           SELECT m.id \
           FROM memory_entries m \
           WHERE m.org_id = $1::text \
             AND (m.created_at < $2::timestamptz OR m.retain_until <= now()) \
             AND (m.hold_until IS NULL OR m.hold_until <= now()) \
           ORDER BY m.created_at, m.id \
           LIMIT $3 \
           FOR UPDATE SKIP LOCKED \
         ) \
         DELETE FROM memory_entries m \
         USING expired \
         WHERE m.id = expired.id",
    )
    .bind(target_org)
    .bind(cutoff)
    .bind(batch_size)
    .execute(pool)
    .await
    .map(|done| done.rows_affected())
}

pub async fn lock_due_stored_objects(
    conn: &mut PgConnection,
    batch_size: i64,
) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT id FROM stored_objects \
         WHERE check_after <= now() \
         ORDER BY check_after, id \
         LIMIT $1 \
         FOR UPDATE SKIP LOCKED",
    )
    .bind(batch_size)
    .fetch_all(&mut *conn)
    .await
}

/// Leases the locked rows. A validation replay of the event, or a child of a run
/// that something else removed, can outlive the owner and holds the file.
pub async fn claim_stored_objects(
    conn: &mut PgConnection,
    provider: &str,
    location: &str,
    ids: &[String],
) -> Result<Vec<ClaimedStoredObject>, sqlx::Error> {
    sqlx::query_as(
        "WITH looked AS MATERIALIZED ( \
           SELECT so.id, \
             CASE WHEN so.root_run_id IS NOT NULL \
               THEN EXISTS (SELECT 1 FROM runs r WHERE r.id = so.root_run_id AND r.org_id = so.org_id) \
               ELSE EXISTS (SELECT 1 FROM trigger_events te WHERE te.id = so.trigger_event_id AND te.org_id = so.org_id) \
             END AS owned, \
             CASE WHEN so.root_run_id IS NOT NULL \
               THEN EXISTS (SELECT 1 FROM runs child WHERE child.parent_run_id = so.root_run_id) \
               ELSE EXISTS ( \
                 SELECT 1 FROM runs replay \
                 WHERE replay.org_id = so.org_id AND replay.replay_mode = 'validation' \
                   AND left((replay.input_json -> 'input') ->> 'sourceTriggerEventId', 200) = left(so.trigger_event_id, 200)) \
             END AS held, \
             (so.provider = $1::text AND so.location = $2::text) AS reachable \
           FROM stored_objects so \
           WHERE so.id = ANY($3::text[]) \
         ) \
         UPDATE stored_objects so \
         SET check_after = now() + CASE \
           WHEN looked.owned THEN interval '7 days' \
           WHEN looked.held OR NOT looked.reachable THEN interval '1 day' \
           ELSE interval '30 minutes' END \
         FROM looked \
         WHERE so.id = looked.id \
         RETURNING so.id, so.org_id, so.root_run_id, so.object_key, \
           so.location, (NOT looked.owned AND NOT looked.held)::boolean AS orphaned, \
           looked.reachable::boolean AS reachable",
    )
    .bind(provider)
    .bind(location)
    .bind(ids)
    .fetch_all(&mut *conn)
    .await
}

pub async fn delete_stored_objects(pool: &PgPool, ids: &[String]) -> Result<u64, sqlx::Error> {
    sqlx::query("DELETE FROM stored_objects WHERE id = ANY($1::text[])")
        .bind(ids)
        .execute(pool)
        .await
        .map(|done| done.rows_affected())
}

pub async fn purge_expired_eval_datasets(
    pool: &PgPool,
    now_at: DateTime<Utc>,
    batch_size: i64,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "WITH expired AS ( \
           SELECT dataset.id, dataset.org_id \
           FROM eval_datasets dataset \
           WHERE dataset.retention_days IS NOT NULL \
             AND dataset.retention_days BETWEEN 1 AND 3650 \
             AND dataset.created_at + dataset.retention_days * interval '1 day' \
                 <= $1::timestamptz \
           ORDER BY dataset.created_at ASC, dataset.id ASC \
           FOR UPDATE OF dataset SKIP LOCKED \
           LIMIT $2 \
         ), deleted_examples AS ( \
           DELETE FROM eval_examples example \
           USING expired \
           WHERE example.org_id = expired.org_id \
             AND example.dataset_id = expired.id \
           RETURNING example.id \
         ), deleted_datasets AS ( \
           DELETE FROM eval_datasets dataset \
           USING expired \
           WHERE dataset.org_id = expired.org_id \
             AND dataset.id = expired.id \
           RETURNING dataset.id \
         ) \
         SELECT count(*)::bigint FROM deleted_datasets",
    )
    .bind(now_at)
    .bind(batch_size)
    .fetch_one(pool)
    .await
}

pub async fn purge_authoring_experiences(
    pool: &PgPool,
    as_of: DateTime<Utc>,
    revoked_before: DateTime<Utc>,
    batch_size: i64,
) -> Result<u64, sqlx::Error> {
    sqlx::query(
        "DELETE FROM authoring_experiences WHERE id IN ( \
          SELECT id FROM authoring_experiences \
          WHERE retain_until <= $1::timestamptz \
             OR revoked_at <= $2::timestamptz \
          ORDER BY retain_until,id FOR UPDATE SKIP LOCKED LIMIT $3 \
         )",
    )
    .bind(as_of)
    .bind(revoked_before)
    .bind(batch_size)
    .execute(pool)
    .await
    .map(|done| done.rows_affected())
}

pub async fn delete_unused_oauth_clients(
    pool: &PgPool,
    cutoff: DateTime<Utc>,
) -> Result<u64, sqlx::Error> {
    sqlx::query(
        "DELETE FROM oauth_clients WHERE last_used_at IS NULL AND created_at < $1::timestamptz",
    )
    .bind(cutoff)
    .execute(pool)
    .await
    .map(|done| done.rows_affected())
}

pub async fn delete_expired_oauth_requests(
    pool: &PgPool,
    cutoff: DateTime<Utc>,
) -> Result<u64, sqlx::Error> {
    sqlx::query("DELETE FROM oauth_authorization_requests WHERE expires_at < $1::timestamptz")
        .bind(cutoff)
        .execute(pool)
        .await
        .map(|done| done.rows_affected())
}

pub async fn revoke_unexchanged_oauth_clients(
    pool: &PgPool,
    cutoff: DateTime<Utc>,
) -> Result<u64, sqlx::Error> {
    sqlx::query(
        "UPDATE agent_clients SET revoked_at = now(), revoked_by = 'oauth:unused' \
         WHERE oauth_client_id IS NOT NULL AND access_expires_at IS NULL AND revoked_at IS NULL \
           AND created_at < $1::timestamptz",
    )
    .bind(cutoff)
    .execute(pool)
    .await
    .map(|done| done.rows_affected())
}

pub async fn delete_old_oauth_refresh_history(
    pool: &PgPool,
    cutoff: DateTime<Utc>,
) -> Result<u64, sqlx::Error> {
    sqlx::query("DELETE FROM oauth_refresh_history WHERE rotated_at < $1::timestamptz")
        .bind(cutoff)
        .execute(pool)
        .await
        .map(|done| done.rows_affected())
}

pub async fn expire_agent_gates(pool: &PgPool, now: DateTime<Utc>) -> Result<u64, sqlx::Error> {
    sqlx::query(
        "UPDATE agent_session_gates SET status = 'expired' \
         WHERE status = 'pending' AND expires_at <= $1::timestamptz",
    )
    .bind(now)
    .execute(pool)
    .await
    .map(|done| done.rows_affected())
}

pub async fn clear_expired_agent_gate_content(
    pool: &PgPool,
    cutoff: DateTime<Utc>,
) -> Result<u64, sqlx::Error> {
    sqlx::query(
        "UPDATE agent_session_gates SET content = NULL \
         WHERE content IS NOT NULL AND created_at < $1::timestamptz",
    )
    .bind(cutoff)
    .execute(pool)
    .await
    .map(|done| done.rows_affected())
}
