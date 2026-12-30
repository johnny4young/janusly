//! SQLx queries for all supervised background maintenance, scheduling, reaping,
//! replay campaign, calibration, retention, memory purge, upstream health, and auto-healing loops.

use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::PgPool;
use sqlx::types::Json;

/* ------------------------------ Scheduler --------------------------------- */

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ClaimedScheduleEntryRow {
    pub id: String,
    pub org_id: String,
    pub workflow_id: String,
    pub workflow_version_id: String,
    pub node_id: String,
    pub cron_expression: String,
    pub claimed_due_at: Option<DateTime<Utc>>,
    pub due_at: Option<DateTime<Utc>>,
}

pub async fn claim_due_schedule_entries(
    pool: &PgPool,
    now: DateTime<Utc>,
    lease_until: DateTime<Utc>,
    limit: i64,
) -> Result<Vec<ClaimedScheduleEntryRow>, sqlx::Error> {
    sqlx::query_as::<_, ClaimedScheduleEntryRow>(
        "UPDATE schedule_entries SET next_fire_at = $2, claimed_due_at = claimed.due_at \
         FROM ( \
           SELECT due.id, COALESCE(due.claimed_due_at, due.next_fire_at) AS due_at \
           FROM schedule_entries AS due \
           WHERE due.enabled = true AND due.next_fire_at <= $1 \
           ORDER BY due.next_fire_at \
           LIMIT $3 \
           FOR UPDATE SKIP LOCKED \
         ) AS claimed \
         WHERE schedule_entries.id = claimed.id \
         RETURNING schedule_entries.id, schedule_entries.org_id, schedule_entries.workflow_id, \
                   schedule_entries.workflow_version_id, schedule_entries.node_id, \
                   schedule_entries.cron_expression, schedule_entries.claimed_due_at, claimed.due_at",
    )
    .bind(now)
    .bind(lease_until)
    .bind(limit)
    .fetch_all(pool)
    .await
}

pub async fn advance_schedule_entry(
    pool: &PgPool,
    id: &str,
    next_fire_at: DateTime<Utc>,
    last_run_at: DateTime<Utc>,
    last_run_id: &str,
    claimed_due_at: Option<DateTime<Utc>>,
) -> Result<u64, sqlx::Error> {
    sqlx::query(
        "UPDATE schedule_entries \
         SET next_fire_at = $2, last_run_at = $3, claimed_due_at = NULL, \
             last_run_id = CASE WHEN $4 = '' THEN last_run_id ELSE $4 END, \
             updated_at = now() \
         WHERE id = $1 AND claimed_due_at IS NOT DISTINCT FROM $5",
    )
    .bind(id)
    .bind(next_fire_at)
    .bind(last_run_at)
    .bind(last_run_id)
    .bind(claimed_due_at)
    .execute(pool)
    .await
    .map(|r| r.rows_affected())
}

pub async fn disable_schedule_entry(pool: &PgPool, id: &str) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE schedule_entries SET enabled = false, updated_at = now() WHERE id = $1")
        .bind(id)
        .execute(pool)
        .await
        .map(|_| ())
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ScheduleWorkflowStateRow {
    pub status: String,
    pub deleted_at: Option<DateTime<Utc>>,
}

pub async fn get_workflow_state_for_schedule(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
) -> Result<Option<ScheduleWorkflowStateRow>, sqlx::Error> {
    sqlx::query_as::<_, ScheduleWorkflowStateRow>(
        "SELECT status, deleted_at FROM workflows WHERE org_id = $1 AND id = $2",
    )
    .bind(org_id)
    .bind(workflow_id)
    .fetch_optional(pool)
    .await
}

/* ------------------------- Stalled Node Reaper ---------------------------- */

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct StalledRunningNodeRow {
    pub id: String,
    pub run_id: String,
    pub org_id: String,
    pub node_id: String,
    pub attempt: i32,
    pub queue_publication_generation: i32,
    pub started_at: Option<DateTime<Utc>>,
    pub heartbeat_at: Option<DateTime<Utc>>,
    pub run_status: String,
}

pub async fn find_stalled_running_nodes(
    pool: &PgPool,
    threshold_seconds: f64,
    batch_size: i64,
) -> Result<Vec<StalledRunningNodeRow>, sqlx::Error> {
    sqlx::query_as::<_, StalledRunningNodeRow>(
        "SELECT rn.id, rn.run_id, rn.org_id, rn.node_id, COALESCE(rn.attempts, 1)::int AS attempt, \
                rn.queue_publication_generation, rn.started_at, rn.heartbeat_at, r.status AS run_status \
         FROM run_nodes rn \
         JOIN runs r ON r.id = rn.run_id \
         WHERE rn.status = 'running' \
           AND COALESCE(rn.heartbeat_at, rn.started_at) < now() - make_interval(secs => $1::float8) \
           AND r.status IN ('running', 'failed', 'cancelled', 'timed_out') \
         ORDER BY COALESCE(rn.heartbeat_at, rn.started_at) \
         LIMIT $2",
    )
    .bind(threshold_seconds)
    .bind(batch_size)
    .fetch_all(pool)
    .await
}

/* ----------------------- Subworkflow Reconciler --------------------------- */

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct DueParentNotificationRow {
    pub id: String,
    pub status: String,
}

pub async fn claim_due_parent_notifications(
    pool: &PgPool,
    now: DateTime<Utc>,
    lease_until: DateTime<Utc>,
    limit: i64,
) -> Result<Vec<DueParentNotificationRow>, sqlx::Error> {
    sqlx::query_as::<_, DueParentNotificationRow>(
        "UPDATE runs SET parent_notification_after = $2 \
         FROM ( \
           SELECT id FROM runs \
           WHERE parent_run_id IS NOT NULL \
             AND parent_node_id IS NOT NULL \
             AND COALESCE(parent_link_kind, 'subworkflow') = 'subworkflow' \
             AND status IN ('succeeded', 'failed', 'cancelled', 'timed_out') \
             AND parent_notification_after IS NOT NULL \
             AND parent_notification_after <= $1 \
           ORDER BY parent_notification_after \
           LIMIT $3 \
           FOR UPDATE SKIP LOCKED \
         ) AS due \
         WHERE runs.id = due.id \
         RETURNING runs.id, runs.status",
    )
    .bind(now)
    .bind(lease_until)
    .bind(limit)
    .fetch_all(pool)
    .await
}

/* -------------------------- Replay Campaign Pump -------------------------- */

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ReplayCampaignRow {
    pub id: String,
    pub org_id: String,
    pub created_by: String,
    pub replayed_count: i32,
    pub failed_count: i32,
    pub cancelled_count: i32,
}

pub async fn claim_due_replay_campaign(
    pool: &PgPool,
) -> Result<Option<ReplayCampaignRow>, sqlx::Error> {
    sqlx::query_as::<_, ReplayCampaignRow>(
        "UPDATE replay_campaigns \
         SET next_dispatch_at = now() + make_interval(secs => pacing_ms / 1000.0), \
             updated_at = now() \
         WHERE id = ( \
           SELECT id FROM replay_campaigns \
           WHERE status = 'running' AND next_dispatch_at <= now() \
           ORDER BY next_dispatch_at \
           LIMIT 1 \
           FOR UPDATE SKIP LOCKED \
         ) \
         RETURNING id, org_id, created_by, replayed_count, failed_count, cancelled_count",
    )
    .fetch_optional(pool)
    .await
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ReplayCampaignItemRow {
    pub id: String,
    pub dead_letter_id: String,
    pub position: i32,
}

pub async fn claim_next_replay_campaign_item(
    pool: &PgPool,
    campaign_id: &str,
    claim_token: &str,
) -> Result<Option<ReplayCampaignItemRow>, sqlx::Error> {
    sqlx::query_as::<_, ReplayCampaignItemRow>(
        "UPDATE replay_campaign_items \
         SET status = 'processing', claim_token = $2, claimed_at = now(), attempt_count = attempt_count + 1 \
         WHERE id = ( \
           SELECT i.id FROM replay_campaign_items i \
           WHERE i.campaign_id = $1 \
             AND (i.status = 'pending' \
                  OR (i.status = 'processing' AND i.claimed_at <= now() - interval '10 minutes')) \
           ORDER BY i.position \
           LIMIT 1 \
           FOR UPDATE SKIP LOCKED \
         ) \
         RETURNING id, dead_letter_id, position",
    )
    .bind(campaign_id)
    .bind(claim_token)
    .fetch_optional(pool)
    .await
}

pub async fn release_replay_campaign_item(
    pool: &PgPool,
    id: &str,
    claim_token: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE replay_campaign_items \
         SET status = 'pending', claim_token = NULL, claimed_at = NULL, attempt_count = attempt_count - 1 \
         WHERE id = $1 AND claim_token = $2",
    )
    .bind(id)
    .bind(claim_token)
    .execute(pool)
    .await
    .map(|_| ())
}

pub async fn get_dead_letter_workflow_status(
    pool: &PgPool,
    org_id: &str,
    dead_letter_id: &str,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar::<_, String>(
        "SELECT w.status FROM dead_letters dl \
         JOIN workflows w ON w.org_id = dl.org_id AND w.id = dl.workflow_json->>'id' \
         WHERE dl.org_id = $1 AND dl.id = $2 AND w.deleted_at IS NULL",
    )
    .bind(org_id)
    .bind(dead_letter_id)
    .fetch_optional(pool)
    .await
}

pub async fn settle_replay_campaign_item(
    pool: &PgPool,
    id: &str,
    claim_token: &str,
    status: &str,
    error: Option<&str>,
) -> Result<u64, sqlx::Error> {
    sqlx::query(
        "WITH settled AS ( \
           UPDATE replay_campaign_items i \
           SET status = $3, error = $4, completed_at = now() \
           WHERE i.id = $1 AND i.claim_token = $2 AND i.status = 'processing' \
           RETURNING i.campaign_id, i.status \
         ) \
         UPDATE replay_campaigns c \
         SET replayed_count = c.replayed_count + (s.status = 'replayed')::int, \
             failed_count = c.failed_count + (s.status = 'failed')::int, \
             updated_at = now() \
         FROM settled s \
         WHERE c.id = s.campaign_id",
    )
    .bind(id)
    .bind(claim_token)
    .bind(status)
    .bind(error)
    .execute(pool)
    .await
    .map(|r| r.rows_affected())
}

pub async fn complete_replay_campaign_if_exhausted(
    pool: &PgPool,
    campaign_id: &str,
) -> Result<Option<ReplayCampaignRow>, sqlx::Error> {
    sqlx::query_as::<_, ReplayCampaignRow>(
        "UPDATE replay_campaigns \
         SET status = 'completed', completed_at = now(), updated_at = now() \
         WHERE id = $1 AND status = 'running' \
           AND NOT EXISTS ( \
             SELECT 1 FROM replay_campaign_items i \
             WHERE i.campaign_id = $1 AND i.status IN ('pending', 'processing') \
           ) \
         RETURNING id, org_id, created_by, replayed_count, failed_count, cancelled_count",
    )
    .bind(campaign_id)
    .fetch_optional(pool)
    .await
}

/* ----------------------------- Retention Sweep ---------------------------- */

pub async fn list_orgs_with_soft_deleted_workflows(
    pool: &PgPool,
) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar::<_, String>(
        "SELECT DISTINCT org_id FROM workflows WHERE deleted_at IS NOT NULL",
    )
    .fetch_all(pool)
    .await
}

pub async fn purge_expired_soft_deleted_workflows_for_org(
    pool: &PgPool,
    org_id: &str,
    cutoff: DateTime<Utc>,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar::<_, i64>(
        "WITH expired_workflows AS ( \
           SELECT w.id, w.org_id FROM workflows w \
           WHERE w.org_id = $1 AND w.deleted_at IS NOT NULL AND w.deleted_at <= $2 \
         ), \
         deleted_versions AS ( \
           DELETE FROM workflow_versions \
           WHERE (org_id, workflow_id) IN (SELECT org_id, id FROM expired_workflows) \
           RETURNING 1 \
         ), \
         deleted_metadata AS ( \
           DELETE FROM workflow_metadata \
           WHERE (org_id, workflow_id) IN (SELECT org_id, id FROM expired_workflows) \
           RETURNING 1 \
         ), \
         deleted_status_pages AS ( \
           DELETE FROM workflow_status_pages \
           WHERE (org_id, workflow_id) IN (SELECT org_id, id FROM expired_workflows) \
           RETURNING 1 \
         ), \
         deleted_budgets AS ( \
           DELETE FROM workflow_budgets \
           WHERE (org_id, workflow_id) IN (SELECT org_id, id FROM expired_workflows) \
           RETURNING 1 \
         ), \
         deleted_presets AS ( \
           DELETE FROM workflow_input_presets \
           WHERE (org_id, workflow_id) IN (SELECT org_id, id FROM expired_workflows) \
           RETURNING 1 \
         ), \
         deleted_qualifications AS ( \
           DELETE FROM workflow_recovery_qualifications \
           WHERE (org_id, workflow_id) IN (SELECT org_id, id FROM expired_workflows) \
           RETURNING 1 \
         ), \
         deleted_schedules AS ( \
           DELETE FROM schedule_entries \
           WHERE (org_id, workflow_id) IN (SELECT org_id, id FROM expired_workflows) \
           RETURNING 1 \
         ), \
         deleted_improvements AS ( \
           DELETE FROM workflow_improvements \
           WHERE (org_id, workflow_id) IN (SELECT org_id, id FROM expired_workflows) \
           RETURNING 1 \
         ), \
         deleted_workflows AS ( \
           DELETE FROM workflows WHERE id IN (SELECT id FROM expired_workflows) \
           RETURNING 1 \
         ) \
         SELECT count(*) FROM deleted_workflows",
    )
    .bind(org_id)
    .bind(cutoff)
    .fetch_one(pool)
    .await
}

pub async fn cleanup_expired_rate_windows(pool: &PgPool) -> Result<u64, sqlx::Error> {
    sqlx::query("DELETE FROM rate_limit_windows WHERE expires_at < now()")
        .execute(pool)
        .await
        .map(|r| r.rows_affected())
}

pub async fn cleanup_expired_sso_nonces(pool: &PgPool) -> Result<u64, sqlx::Error> {
    sqlx::query("DELETE FROM sso_state_nonces WHERE expires_at <= now()")
        .execute(pool)
        .await
        .map(|r| r.rows_affected())
}

pub async fn delete_silent_worker_instances(pool: &PgPool) -> Result<u64, sqlx::Error> {
    sqlx::query("DELETE FROM worker_instances WHERE last_seen_at < now() - interval '24 hours'")
        .execute(pool)
        .await
        .map(|r| r.rows_affected())
}

pub async fn delete_expired_agent_sessions_batch(
    pool: &PgPool,
    cutoff: DateTime<Utc>,
    batch_size: i64,
) -> Result<u64, sqlx::Error> {
    sqlx::query(
        "WITH doomed AS ( \
           SELECT a.id FROM agent_sessions a \
           WHERE a.last_event_at < $1 \
           ORDER BY a.last_event_at \
           LIMIT $2 \
           FOR UPDATE SKIP LOCKED \
         ) \
         DELETE FROM agent_sessions s USING doomed \
         WHERE s.id = doomed.id AND s.last_event_at < $1",
    )
    .bind(cutoff)
    .bind(batch_size)
    .execute(pool)
    .await
    .map(|r| r.rows_affected())
}

/* ------------------------- Memory Consent Purge --------------------------- */

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct MemoryRevokedOrgRow {
    pub org_id: String,
    pub updated_at: DateTime<Utc>,
}

pub async fn list_memory_consent_revoked_orgs(
    pool: &PgPool,
    cutoff: DateTime<Utc>,
) -> Result<Vec<MemoryRevokedOrgRow>, sqlx::Error> {
    sqlx::query_as::<_, MemoryRevokedOrgRow>(
        "SELECT org_id, updated_at FROM org_configs \
         WHERE key = 'memory.enabled' AND value_json = 'false'::jsonb AND updated_at <= $1",
    )
    .bind(cutoff)
    .fetch_all(pool)
    .await
}

pub async fn purge_memory_entries_for_org(pool: &PgPool, org_id: &str) -> Result<u64, sqlx::Error> {
    sqlx::query("DELETE FROM memory_entries WHERE org_id = $1")
        .bind(org_id)
        .execute(pool)
        .await
        .map(|r| r.rows_affected())
}

pub async fn purge_authoring_experiences_for_org(
    pool: &PgPool,
    org_id: &str,
) -> Result<u64, sqlx::Error> {
    sqlx::query("DELETE FROM authoring_experiences WHERE org_id = $1")
        .bind(org_id)
        .execute(pool)
        .await
        .map(|r| r.rows_affected())
}

/* -------------------------- Run Summary Memory ---------------------------- */

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct RunSummaryMemoryJobRow {
    pub org_id: String,
    pub run_id: String,
    pub lease_token: String,
    pub attempts: i32,
}

pub async fn enqueue_run_summary_memory_job(
    pool: &PgPool,
    org_id: &str,
    run_id: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO run_summary_memory_jobs (org_id, run_id) \
         VALUES ($1, $2) ON CONFLICT (org_id, run_id) DO NOTHING",
    )
    .bind(org_id)
    .bind(run_id)
    .execute(pool)
    .await
    .map(|_| ())
}

pub async fn enqueue_run_summary_memory_job_if_enabled_tx(
    conn: &mut sqlx::PgConnection,
    org_id: &str,
    run_id: &str,
) -> Result<u64, sqlx::Error> {
    sqlx::query(
        "INSERT INTO run_summary_memory_jobs (org_id, run_id) \
         SELECT $1, $2 \
         WHERE EXISTS ( \
           SELECT 1 FROM org_configs \
           WHERE org_id = $1 AND key = 'memory.enabled' AND value_json = 'true'::jsonb \
         ) \
         ON CONFLICT (org_id, run_id) DO NOTHING",
    )
    .bind(org_id)
    .bind(run_id)
    .execute(conn)
    .await
    .map(|r| r.rows_affected())
}

pub async fn claim_run_summary_memory_job(
    pool: &PgPool,
    lease_token: &str,
    lease_secs: f64,
) -> Result<Option<RunSummaryMemoryJobRow>, sqlx::Error> {
    sqlx::query_as::<_, RunSummaryMemoryJobRow>(
        "WITH candidate AS ( \
           SELECT org_id, run_id \
           FROM run_summary_memory_jobs \
           WHERE completed_at IS NULL \
             AND next_attempt_at <= clock_timestamp() \
             AND (lease_expires_at IS NULL OR lease_expires_at <= clock_timestamp()) \
           ORDER BY next_attempt_at, created_at, run_id \
           FOR UPDATE SKIP LOCKED \
           LIMIT 1 \
         ) \
         UPDATE run_summary_memory_jobs job \
         SET lease_token = $1, \
             lease_expires_at = clock_timestamp() + make_interval(secs => $2::double precision), \
             attempts = job.attempts + 1, \
             updated_at = clock_timestamp() \
         FROM candidate \
         WHERE job.org_id = candidate.org_id AND job.run_id = candidate.run_id \
         RETURNING job.org_id, job.run_id, job.lease_token, job.attempts",
    )
    .bind(lease_token)
    .bind(lease_secs)
    .fetch_optional(pool)
    .await
}

pub async fn complete_run_summary_memory_job(
    pool: &PgPool,
    org_id: &str,
    run_id: &str,
    lease_token: &str,
    last_error: &str,
) -> Result<u64, sqlx::Error> {
    sqlx::query(
        "UPDATE run_summary_memory_jobs \
         SET completed_at = clock_timestamp(), lease_token = NULL, lease_expires_at = NULL, \
             last_error = NULLIF($4, ''), updated_at = clock_timestamp() \
         WHERE org_id = $1 AND run_id = $2 AND lease_token = $3",
    )
    .bind(org_id)
    .bind(run_id)
    .bind(lease_token)
    .bind(last_error)
    .execute(pool)
    .await
    .map(|r| r.rows_affected())
}

pub async fn retry_run_summary_memory_job(
    pool: &PgPool,
    org_id: &str,
    run_id: &str,
    lease_token: &str,
    delay_secs: f64,
    reason: &str,
) -> Result<u64, sqlx::Error> {
    sqlx::query(
        "UPDATE run_summary_memory_jobs \
         SET next_attempt_at = clock_timestamp() + make_interval(secs => $4::double precision), \
             lease_token = NULL, lease_expires_at = NULL, last_error = $5, \
             updated_at = clock_timestamp() \
         WHERE org_id = $1 AND run_id = $2 AND lease_token = $3",
    )
    .bind(org_id)
    .bind(run_id)
    .bind(lease_token)
    .bind(delay_secs)
    .bind(reason)
    .execute(pool)
    .await
    .map(|r| r.rows_affected())
}

pub async fn has_run_summary_memory_entry(
    pool: &PgPool,
    org_id: &str,
    run_id: &str,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS ( \
           SELECT 1 FROM memory_entries \
           WHERE org_id = $1 AND run_id = $2 AND kind = 'run_summary' \
         )",
    )
    .bind(org_id)
    .bind(run_id)
    .fetch_one(pool)
    .await
}

/* ------------------------- Confidence Calibration ------------------------- */

pub async fn list_orgs_with_feedback(
    pool: &PgPool,
    window_days: i32,
    after_org_id: Option<&str>,
) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar::<_, String>(
        "SELECT DISTINCT org_id FROM recovery_feedback \
         WHERE raw_confidence IS NOT NULL \
           AND created_at >= now() - make_interval(days => $1::int) \
           AND ($2::text IS NULL OR org_id > $2) \
         ORDER BY org_id \
         LIMIT 500",
    )
    .bind(window_days)
    .bind(after_org_id)
    .fetch_all(pool)
    .await
}

pub async fn list_calibratable_approaches(
    pool: &PgPool,
    org_id: &str,
    window_days: i32,
) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar::<_, String>(
        "SELECT DISTINCT approach_label FROM recovery_feedback \
         WHERE org_id = $1 AND raw_confidence IS NOT NULL \
           AND created_at >= now() - make_interval(days => $2::int)",
    )
    .bind(org_id)
    .bind(window_days)
    .fetch_all(pool)
    .await
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct CalibrationSampleRow {
    pub raw_confidence: Option<i32>,
    pub accepted: bool,
}

pub async fn list_calibration_samples(
    pool: &PgPool,
    org_id: &str,
    approach_label: &str,
    window_days: i32,
) -> Result<Vec<CalibrationSampleRow>, sqlx::Error> {
    sqlx::query_as::<_, CalibrationSampleRow>(
        "SELECT raw_confidence, accepted FROM recovery_feedback \
         WHERE org_id = $1 AND approach_label = $2 AND raw_confidence IS NOT NULL \
           AND created_at >= now() - make_interval(days => $3::int) \
         ORDER BY created_at DESC \
         LIMIT 5000",
    )
    .bind(org_id)
    .bind(approach_label)
    .bind(window_days)
    .fetch_all(pool)
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn upsert_confidence_calibration(
    pool: &PgPool,
    id: &str,
    org_id: &str,
    approach_label: &str,
    accept_rate: f32,
    sample_size: i32,
    curve_slope: f32,
    curve_intercept: f32,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO confidence_calibrations \
           (id, org_id, approach_label, accept_rate, sample_size, curve_slope, curve_intercept, last_computed_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, now()) \
         ON CONFLICT (org_id, approach_label) DO UPDATE SET \
           accept_rate = EXCLUDED.accept_rate, \
           sample_size = EXCLUDED.sample_size, \
           curve_slope = EXCLUDED.curve_slope, \
           curve_intercept = EXCLUDED.curve_intercept, \
           last_computed_at = now()",
    )
    .bind(id)
    .bind(org_id)
    .bind(approach_label)
    .bind(accept_rate)
    .bind(sample_size)
    .bind(curve_slope)
    .bind(curve_intercept)
    .execute(pool)
    .await
    .map(|_| ())
}

/* ------------------------- Upstream Health Poller ------------------------- */

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct UpstreamHealthSourceRow {
    pub id: String,
    pub org_id: String,
    pub name: String,
    pub kind: String,
    pub url: String,
    pub expected_components: Json<Value>,
    pub check_interval_seconds: i32,
    pub consecutive_failures: i32,
    pub failure_threshold: i32,
    pub last_degraded: bool,
}

pub async fn claim_due_upstream_health_sources(
    pool: &PgPool,
    limit: i64,
) -> Result<Vec<UpstreamHealthSourceRow>, sqlx::Error> {
    sqlx::query_as::<_, UpstreamHealthSourceRow>(
        "UPDATE upstream_health_sources SET last_checked_at = now() \
         FROM ( \
           SELECT due.id FROM upstream_health_sources AS due \
           WHERE due.enabled = true \
             AND (due.last_checked_at IS NULL \
                  OR due.last_checked_at <= now() - make_interval(secs => due.check_interval_seconds)) \
           ORDER BY due.last_checked_at NULLS FIRST \
           LIMIT $1 \
           FOR UPDATE SKIP LOCKED \
         ) AS claimed \
         WHERE upstream_health_sources.id = claimed.id \
         RETURNING upstream_health_sources.id, upstream_health_sources.org_id, \
                   upstream_health_sources.name, upstream_health_sources.kind, \
                   upstream_health_sources.url, upstream_health_sources.expected_components, \
                   upstream_health_sources.check_interval_seconds, \
                   upstream_health_sources.consecutive_failures, \
                   upstream_health_sources.failure_threshold, \
                   upstream_health_sources.last_degraded",
    )
    .bind(limit)
    .fetch_all(pool)
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn record_upstream_status(
    pool: &PgPool,
    org_id: &str,
    id: &str,
    last_status: &str,
    last_degraded: bool,
    consecutive_failures: i32,
    last_error_reason: Option<&str>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE upstream_health_sources \
         SET last_status = $3, last_degraded = $4, consecutive_failures = $5, \
             last_error_reason = $6, last_checked_at = now(), updated_at = now() \
         WHERE org_id = $1 AND id = $2",
    )
    .bind(org_id)
    .bind(id)
    .bind(last_status)
    .bind(last_degraded)
    .bind(consecutive_failures)
    .bind(last_error_reason)
    .execute(pool)
    .await
    .map(|_| ())
}

/* ----------------------------- Auto-Healing ------------------------------- */

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ValidatingHealingRunRow {
    pub id: String,
    pub org_id: String,
    pub validation_run_id: String,
    pub run_status: String,
}

pub async fn list_terminal_validating_healing_runs(
    pool: &PgPool,
    limit: i64,
) -> Result<Vec<ValidatingHealingRunRow>, sqlx::Error> {
    sqlx::query_as::<_, ValidatingHealingRunRow>(
        "SELECT a.id, a.org_id, a.validation_run_id, r.status AS run_status \
         FROM auto_healing_runs a \
         JOIN runs r ON r.id = a.validation_run_id AND r.org_id = a.org_id \
         WHERE a.status = 'validating' \
           AND a.validation_run_id IS NOT NULL \
           AND r.status IN ('succeeded', 'failed', 'cancelled', 'timed_out') \
         LIMIT $1",
    )
    .bind(limit)
    .fetch_all(pool)
    .await
}

pub async fn set_auto_healing_validation_outcome(
    pool: &PgPool,
    org_id: &str,
    id: &str,
    new_status: &str,
) -> Result<u64, sqlx::Error> {
    sqlx::query(
        "UPDATE auto_healing_runs \
         SET status = $3, updated_at = now() \
         WHERE org_id = $1 AND id = $2 AND status = 'validating'",
    )
    .bind(org_id)
    .bind(id)
    .bind(new_status)
    .execute(pool)
    .await
    .map(|r| r.rows_affected())
}
