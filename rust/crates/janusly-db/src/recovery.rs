use chrono::{DateTime, Utc};
use serde_json::value::RawValue;
use sqlx::types::Json;
use sqlx::{FromRow, PgPool, Postgres, QueryBuilder};

#[derive(Debug, Clone, FromRow)]
pub struct RecoveryCaseRow {
    pub id: String,
    pub org_id: String,
    pub run_id: String,
    pub workflow_id: Option<String>,
    pub workflow_version_id: String,
    pub source: String,
    pub detector_id: String,
    pub source_node_id: String,
    pub detector_kind: String,
    pub action: String,
    pub message: String,
    pub details_json: Option<Json<Box<RawValue>>>,
    pub state: String,
    pub revision: i64,
    pub created_by: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub resolved_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct RecoveryImpactRollupRow {
    pub org_id: String,
    pub total_recovered: i32,
    pub downtime_ended_ms: i64,
    pub first_recovered_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct RecoveryItemRow {
    pub id: String,
    pub org_id: String,
    pub dead_letter_id: String,
    pub workflow_id: Option<String>,
    pub owner: Option<String>,
    pub severity: String,
    pub status: String,
    pub sla_target_at: DateTime<Utc>,
    pub resolution_reason: Option<String>,
    pub resolved_by: Option<String>,
    pub resolved_at: Option<DateTime<Utc>>,
    pub comments: Json<Box<RawValue>>,
    pub error_signature: Option<String>,
    pub occurrence_count: i32,
    pub first_action_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct RecoveryItemHandoffRow {
    pub id: String,
    pub org_id: String,
    pub recovery_item_id: String,
    pub destination: String,
    pub credential_name: String,
    pub external_id: Option<String>,
    pub external_url: Option<String>,
    pub idempotency_key: String,
    pub last_outcome: String,
    pub last_status_code: Option<i32>,
    pub last_error: Option<String>,
    pub last_latency_ms: Option<i32>,
    pub dispatch_count: i32,
    pub first_dispatched_at: DateTime<Utc>,
    pub last_dispatched_at: DateTime<Utc>,
    pub created_by: Option<String>,
}

#[derive(Debug, Clone, FromRow)]
pub struct RecoveryItemChildRow {
    pub id: String,
    pub dead_letter_id: String,
    pub occurred_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct RecoveryQueueDbRow {
    pub id: String,
    pub run_id: String,
    pub node_id: String,
    pub attempt: i32,
    pub error_json: Option<Json<Box<RawValue>>>,
    pub status: String,
    pub replayed_at: Option<DateTime<Utc>>,
    pub created_at: Option<DateTime<Utc>>,
    pub node_type: Option<String>,
    pub workflow_name: Option<String>,
    pub ri_id: Option<String>,
    pub ri_owner: Option<String>,
    pub ri_severity: Option<String>,
    pub ri_status: Option<String>,
    pub ri_sla_target_at: Option<DateTime<Utc>>,
    pub ri_resolution_reason: Option<String>,
    pub ri_comments: Option<Json<Box<RawValue>>>,
    pub ri_workflow_id: Option<String>,
    pub metadata_workflow_id: Option<String>,
    pub ri_occurrence_count: Option<i32>,
    pub ri_last_occurred_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct VerifiedRecoveryStatsRow {
    pub sample_size: i32,
    pub p50_ms: f64,
    pub p90_ms: f64,
    pub mttr_avg_ms: f64,
    pub downtime_ended_ms: f64,
}

#[derive(Debug, Clone, FromRow)]
pub struct RecoveryDashboardSignalsRow {
    pub succeeded: i32,
    pub failed: i32,
    pub cancelled: i32,
    pub running: i32,
    pub queued: i32,
    pub total: i32,
    pub approvals_pending: i32,
    pub p95_latency_ms: f64,
    pub replay_total_entries: i32,
    pub replayed_success: i32,
    pub replayed_and_reopened: i32,
    pub sla_resolved: i32,
    pub sla_met: i32,
}

#[derive(Debug, Clone, FromRow)]
pub struct CostByProviderRow {
    pub provider: String,
    pub model: String,
    pub usd: f64,
    pub tokens: f64,
    pub input_tokens: f64,
    pub cached_input_tokens: f64,
    pub cache_creation_input_tokens: f64,
    pub calls: f64,
    pub aggregated: bool,
}

#[derive(Debug, Clone, FromRow)]
pub struct MttrTrendRow {
    pub day: String,
    pub median_ms: i64,
}

#[derive(Debug, Clone, FromRow)]
pub struct ResolvedRecoveryFailureRow {
    pub node_id: String,
    pub node_json: Option<Json<Box<RawValue>>>,
    pub error_json: Option<Json<Box<RawValue>>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct TimeToFirstActionRow {
    pub sample_size: i32,
    pub avg_seconds: f64,
    pub p95_seconds: f64,
}

#[derive(Debug, Clone, FromRow)]
pub struct RecoveryRecurrenceRow {
    pub resolved: i32,
    pub recurred: i32,
}

#[derive(Debug, Clone, FromRow)]
pub struct DeadLetterFailureSampleRow {
    pub id: String,
    pub run_id: String,
    pub node_id: String,
    pub error_json: Option<Json<Box<RawValue>>>,
    pub created_at: Option<DateTime<Utc>>,
    pub input_json: Option<Json<Box<RawValue>>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct FailedRunNodeSampleRow {
    pub run_id: String,
    pub node_id: String,
    pub error_json: Option<Json<Box<RawValue>>>,
    pub finished_at: Option<DateTime<Utc>>,
    pub input_json: Option<Json<Box<RawValue>>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct DecisionEventRow {
    pub id: String,
    pub run_id: String,
    pub node_id: Option<String>,
    pub payload: Option<Json<Box<RawValue>>>,
}

pub struct QueueCursorParams<'a> {
    pub created_at: DateTime<Utc>,
    pub id: &'a str,
    pub severity_key: Option<&'a str>,
    pub sla_key: Option<DateTime<Utc>>,
}

pub struct RecoveryQueueFilter<'a> {
    pub status: Option<&'a str>,
    pub owner: Option<&'a str>,
    pub severity: Option<&'a str>,
    pub search_like_pattern: Option<&'a str>,
    pub day_range: Option<(DateTime<Utc>, DateTime<Utc>)>,
    pub sort: &'a str,
    pub cursor: Option<QueueCursorParams<'a>>,
    pub limit: i64,
}

pub async fn list_recovery_queue(
    pool: &PgPool,
    org_id: &str,
    q: &RecoveryQueueFilter<'_>,
) -> Result<Vec<RecoveryQueueDbRow>, sqlx::Error> {
    let mut qb: QueryBuilder<'_, Postgres> = QueryBuilder::new(
        r#"
        SELECT dl.id, dl.run_id, dl.node_id, dl.attempt, dl.error_json, dl.status,
               dl.replayed_at, dl.created_at,
               dl.node_json->>'type' AS node_type,
               dl.workflow_json->>'name' AS workflow_name,
               ri.id AS ri_id, ri.owner AS ri_owner, ri.severity AS ri_severity,
               ri.status AS ri_status, ri.sla_target_at AS ri_sla_target_at,
               ri.resolution_reason AS ri_resolution_reason, ri.comments AS ri_comments,
               ri.workflow_id AS ri_workflow_id, wf.id AS metadata_workflow_id,
               ri.occurrence_count AS ri_occurrence_count, ri.last_occurred_at AS ri_last_occurred_at
        FROM dead_letters dl
        LEFT JOIN recovery_items ri ON ri.org_id = dl.org_id AND ri.dead_letter_id = dl.id
        LEFT JOIN workflows wf ON wf.org_id = dl.org_id AND wf.id = ri.workflow_id
        WHERE dl.org_id = "#,
    );
    qb.push_bind(org_id);
    qb.push(" AND dl.replay_mode IS NULL");

    if let Some(status) = q.status {
        qb.push(" AND dl.status = ");
        qb.push_bind(status);
    }
    if let Some(owner) = q.owner {
        qb.push(" AND ri.owner = ");
        qb.push_bind(owner);
    }
    if let Some(severity) = q.severity {
        qb.push(" AND ri.severity = ");
        qb.push_bind(severity);
    }
    if let Some((start, end)) = q.day_range {
        qb.push(" AND dl.created_at >= ");
        qb.push_bind(start);
        qb.push(" AND dl.created_at < ");
        qb.push_bind(end);
    }
    if let Some(pattern) = q.search_like_pattern {
        qb.push(" AND (dl.node_id || chr(31) || dl.run_id || chr(31) || COALESCE(dl.error_json->>'message', '')) ILIKE ");
        qb.push_bind(pattern);
        qb.push(r" ESCAPE '\'");
    }

    if let Some(ref c) = q.cursor {
        match q.sort {
            "oldest" => {
                qb.push(" AND (dl.created_at > ");
                qb.push_bind(c.created_at);
                qb.push(" OR (dl.created_at = ");
                qb.push_bind(c.created_at);
                qb.push(" AND dl.id > ");
                qb.push_bind(c.id);
                qb.push("))");
            }
            "severity" => match c.severity_key {
                None => {
                    qb.push(" AND (ri.severity IS NULL AND (dl.created_at < ");
                    qb.push_bind(c.created_at);
                    qb.push(" OR (dl.created_at = ");
                    qb.push_bind(c.created_at);
                    qb.push(" AND dl.id < ");
                    qb.push_bind(c.id);
                    qb.push(")))");
                }
                Some(k) => {
                    qb.push(" AND (ri.severity > ");
                    qb.push_bind(k);
                    qb.push(" OR ri.severity IS NULL OR (ri.severity = ");
                    qb.push_bind(k);
                    qb.push(" AND (dl.created_at < ");
                    qb.push_bind(c.created_at);
                    qb.push(" OR (dl.created_at = ");
                    qb.push_bind(c.created_at);
                    qb.push(" AND dl.id < ");
                    qb.push_bind(c.id);
                    qb.push("))))");
                }
            },
            "sla" => match c.sla_key {
                None => {
                    qb.push(" AND (ri.sla_target_at IS NULL AND (dl.created_at < ");
                    qb.push_bind(c.created_at);
                    qb.push(" OR (dl.created_at = ");
                    qb.push_bind(c.created_at);
                    qb.push(" AND dl.id < ");
                    qb.push_bind(c.id);
                    qb.push(")))");
                }
                Some(at) => {
                    qb.push(" AND (ri.sla_target_at > ");
                    qb.push_bind(at);
                    qb.push(" OR ri.sla_target_at IS NULL OR (ri.sla_target_at = ");
                    qb.push_bind(at);
                    qb.push(" AND (dl.created_at < ");
                    qb.push_bind(c.created_at);
                    qb.push(" OR (dl.created_at = ");
                    qb.push_bind(c.created_at);
                    qb.push(" AND dl.id < ");
                    qb.push_bind(c.id);
                    qb.push("))))");
                }
            },
            _ => {
                qb.push(" AND (dl.created_at < ");
                qb.push_bind(c.created_at);
                qb.push(" OR (dl.created_at = ");
                qb.push_bind(c.created_at);
                qb.push(" AND dl.id < ");
                qb.push_bind(c.id);
                qb.push("))");
            }
        }
    }

    match q.sort {
        "oldest" => qb.push(" ORDER BY dl.created_at ASC, dl.id ASC"),
        "severity" => {
            qb.push(" ORDER BY ri.severity ASC NULLS LAST, dl.created_at DESC, dl.id DESC")
        }
        "sla" => {
            qb.push(" ORDER BY ri.sla_target_at ASC NULLS LAST, dl.created_at DESC, dl.id DESC")
        }
        _ => qb.push(" ORDER BY dl.created_at DESC, dl.id DESC"),
    };
    qb.push(" LIMIT ");
    qb.push_bind(q.limit);

    qb.build_query_as::<RecoveryQueueDbRow>()
        .fetch_all(pool)
        .await
}

pub async fn list_recovery_cases(
    pool: &PgPool,
    org_id: &str,
    run_id: Option<&str>,
    open_only: bool,
    page_limit: i32,
) -> Result<Vec<RecoveryCaseRow>, sqlx::Error> {
    sqlx::query_as::<_, RecoveryCaseRow>(
        r#"
        SELECT id, org_id, run_id, workflow_id, workflow_version_id, source,
               detector_id, source_node_id, detector_kind, action, message,
               details_json, state, revision, created_by, created_at, updated_at, resolved_at
        FROM recovery_cases
        WHERE org_id = $1
          AND source = 'semantic_violation'
          AND ($2::text IS NULL OR run_id = $2::text)
          AND (NOT $3::boolean OR state NOT IN ('verified_recovered','recurred','accepted_loss','abandoned'))
        ORDER BY created_at DESC, id DESC
        LIMIT $4
        "#,
    )
    .bind(org_id)
    .bind(run_id)
    .bind(open_only)
    .bind(page_limit)
    .fetch_all(pool)
    .await
}

pub async fn get_recovery_impact_rollup(
    pool: &PgPool,
    org_id: &str,
) -> Result<Option<RecoveryImpactRollupRow>, sqlx::Error> {
    sqlx::query_as::<_, RecoveryImpactRollupRow>(
        r#"
        SELECT org_id, total_recovered, downtime_ended_ms, first_recovered_at
        FROM recovery_impact_rollups
        WHERE org_id = $1
        "#,
    )
    .bind(org_id)
    .fetch_optional(pool)
    .await
}

pub async fn count_operator_recoveries(
    pool: &PgPool,
    org_id: &str,
    user_id: &str,
    since: DateTime<Utc>,
) -> Result<i32, sqlx::Error> {
    sqlx::query_scalar::<_, i32>(
        r#"
        SELECT count(*)::int
        FROM recovery_impact_events e
        JOIN runs r ON r.id = e.run_id AND r.org_id = e.org_id
        WHERE e.org_id = $1 AND e.user_id = $2
          AND e.recovered_at >= $3::timestamptz
          AND r.replay_mode IS NULL
        "#,
    )
    .bind(org_id)
    .bind(user_id)
    .bind(since)
    .fetch_one(pool)
    .await
}

pub async fn list_recovery_items(
    pool: &PgPool,
    org_id: &str,
) -> Result<Vec<RecoveryItemRow>, sqlx::Error> {
    sqlx::query_as::<_, RecoveryItemRow>(
        r#"
        SELECT id, org_id, dead_letter_id, workflow_id, owner, severity, status,
               sla_target_at, resolution_reason, resolved_by, resolved_at,
               comments, error_signature, occurrence_count, first_action_at, created_at
        FROM recovery_items
        WHERE org_id = $1
        ORDER BY created_at DESC, id DESC
        LIMIT 100
        "#,
    )
    .bind(org_id)
    .fetch_all(pool)
    .await
}

pub async fn get_recovery_item_by_id(
    pool: &PgPool,
    org_id: &str,
    id: &str,
) -> Result<Option<RecoveryItemRow>, sqlx::Error> {
    sqlx::query_as::<_, RecoveryItemRow>(
        r#"
        SELECT id, org_id, dead_letter_id, workflow_id, owner, severity, status,
               sla_target_at, resolution_reason, resolved_by, resolved_at,
               comments, error_signature, occurrence_count, first_action_at, created_at
        FROM recovery_items
        WHERE org_id = $1 AND id = $2
        "#,
    )
    .bind(org_id)
    .bind(id)
    .fetch_optional(pool)
    .await
}

pub async fn list_recovery_item_handoffs(
    pool: &PgPool,
    org_id: &str,
    recovery_item_id: &str,
) -> Result<Vec<RecoveryItemHandoffRow>, sqlx::Error> {
    sqlx::query_as::<_, RecoveryItemHandoffRow>(
        r#"
        SELECT id, org_id, recovery_item_id, destination, credential_name, external_id,
               external_url, idempotency_key, last_outcome, last_status_code, last_error,
               last_latency_ms, dispatch_count, first_dispatched_at, last_dispatched_at, created_by
        FROM recovery_item_handoffs
        WHERE org_id = $1 AND recovery_item_id = $2
        ORDER BY last_dispatched_at DESC
        "#,
    )
    .bind(org_id)
    .bind(recovery_item_id)
    .fetch_all(pool)
    .await
}

pub async fn list_recovery_item_children(
    pool: &PgPool,
    org_id: &str,
    recovery_item_id: &str,
) -> Result<Vec<RecoveryItemChildRow>, sqlx::Error> {
    sqlx::query_as::<_, RecoveryItemChildRow>(
        r#"
        SELECT id, dead_letter_id, occurred_at
        FROM recovery_item_children
        WHERE org_id = $1 AND recovery_item_id = $2
        ORDER BY occurred_at DESC
        LIMIT 200
        "#,
    )
    .bind(org_id)
    .bind(recovery_item_id)
    .fetch_all(pool)
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn transition_recovery_item(
    pool: &PgPool,
    org_id: &str,
    id: &str,
    to_status: &str,
    new_owner: Option<&str>,
    new_severity: Option<&str>,
    resolution_reason: Option<&str>,
    actor: Option<&str>,
    from_statuses: &[&str],
) -> Result<u64, sqlx::Error> {
    let from_vec: Vec<String> = from_statuses.iter().map(|s| (*s).to_owned()).collect();
    let res = sqlx::query(
        r#"
        UPDATE recovery_items
        SET status = $3,
            owner = COALESCE($4::text, owner),
            severity = COALESCE($5::text, severity),
            resolution_reason = CASE WHEN $3 = 'resolved' THEN $6::text ELSE resolution_reason END,
            resolved_by = CASE WHEN $3 = 'resolved' THEN $7::text ELSE resolved_by END,
            resolved_at = CASE WHEN $3 = 'resolved' THEN now() ELSE resolved_at END,
            first_action_at = COALESCE(first_action_at, now()),
            updated_at = now()
        WHERE org_id = $1 AND id = $2 AND status = ANY($8::text[])
        "#,
    )
    .bind(org_id)
    .bind(id)
    .bind(to_status)
    .bind(new_owner)
    .bind(new_severity)
    .bind(resolution_reason)
    .bind(actor)
    .bind(&from_vec)
    .execute(pool)
    .await?;
    Ok(res.rows_affected())
}

pub async fn append_recovery_item_comment(
    pool: &PgPool,
    org_id: &str,
    id: &str,
    comment_json: &serde_json::Value,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        r#"
        UPDATE recovery_items
        SET comments = comments || $3::jsonb, updated_at = now()
        WHERE org_id = $1 AND id = $2 AND jsonb_array_length(comments) < 200
        "#,
    )
    .bind(org_id)
    .bind(id)
    .bind(comment_json)
    .execute(pool)
    .await?;
    Ok(res.rows_affected())
}

#[allow(clippy::too_many_arguments)]
pub async fn upsert_recovery_item_handoff(
    pool: &PgPool,
    id: &str,
    org_id: &str,
    recovery_item_id: &str,
    destination: &str,
    credential_name: &str,
    idempotency_key: &str,
    last_outcome: &str,
    last_error: Option<&str>,
    created_by: Option<&str>,
) -> Result<RecoveryItemHandoffRow, sqlx::Error> {
    sqlx::query_as::<_, RecoveryItemHandoffRow>(
        r#"
        INSERT INTO recovery_item_handoffs (
            id, org_id, recovery_item_id, destination, credential_name,
            idempotency_key, last_outcome, last_error, created_by
        )
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
        ON CONFLICT (org_id, recovery_item_id, destination) DO UPDATE SET
            dispatch_count = recovery_item_handoffs.dispatch_count + 1,
            last_outcome = EXCLUDED.last_outcome,
            last_error = EXCLUDED.last_error,
            last_dispatched_at = now()
        RETURNING id, org_id, recovery_item_id, destination, credential_name, external_id,
                  external_url, idempotency_key, last_outcome, last_status_code, last_error,
                  last_latency_ms, dispatch_count, first_dispatched_at, last_dispatched_at, created_by
        "#,
    )
    .bind(id)
    .bind(org_id)
    .bind(recovery_item_id)
    .bind(destination)
    .bind(credential_name)
    .bind(idempotency_key)
    .bind(last_outcome)
    .bind(last_error)
    .bind(created_by)
    .fetch_one(pool)
    .await
}

pub async fn query_verified_recovery_stats(
    pool: &PgPool,
    org_id: &str,
    window_days: i32,
) -> Result<VerifiedRecoveryStatsRow, sqlx::Error> {
    sqlx::query_as::<_, VerifiedRecoveryStatsRow>(
        r#"
        WITH recovered AS (
          SELECT ie.downtime_ended_ms::float8 AS duration_ms
          FROM recovery_impact_events ie
          JOIN runs r ON r.id = ie.run_id AND r.org_id = ie.org_id
          WHERE ie.org_id = $1 AND r.replay_mode IS NULL
            AND ie.recovered_at >= now() - make_interval(days => $2::int)
        )
        SELECT count(*)::int AS sample_size,
               COALESCE(percentile_cont(0.5) WITHIN GROUP (ORDER BY duration_ms), -1)::float8 AS p50_ms,
               COALESCE(percentile_cont(0.9) WITHIN GROUP (ORDER BY duration_ms), -1)::float8 AS p90_ms,
               COALESCE(avg(duration_ms), -1)::float8 AS mttr_avg_ms,
               COALESCE(sum(duration_ms), 0)::float8 AS downtime_ended_ms
        FROM recovered
        "#,
    )
    .bind(org_id)
    .bind(window_days)
    .fetch_one(pool)
    .await
}

pub async fn query_recovery_dashboard_signals(
    pool: &PgPool,
    org_id: &str,
    since_at: DateTime<Utc>,
) -> Result<RecoveryDashboardSignalsRow, sqlx::Error> {
    sqlx::query_as::<_, RecoveryDashboardSignalsRow>(
        r#"
        WITH recent_runs AS MATERIALIZED (
          SELECT id, status
          FROM runs
          WHERE org_id = $1
            AND created_at >= $2
            AND replay_mode IS NULL
          ORDER BY created_at DESC, id DESC
          LIMIT 10000
        ), event_durations AS MATERIALIZED (
          SELECT e.run_id,
                 extract(epoch FROM (max(e.created_at) - min(e.created_at)))::float8 * 1000 AS duration_ms
          FROM run_events e
          JOIN recent_runs r ON r.id = e.run_id
          GROUP BY e.run_id
          ORDER BY max(e.created_at) DESC, e.run_id DESC
          LIMIT 5000
        ), attempts AS MATERIALIZED (
          SELECT dlq.id, dlq.org_id, dlq.run_id, dlq.node_id,
                 coalesce(dlq.replay_claimed_at, dlq.replayed_at) AS replay_boundary
          FROM dead_letters dlq
          JOIN runs attempt_run ON attempt_run.id = dlq.run_id AND attempt_run.org_id = dlq.org_id
          WHERE dlq.org_id = $1
            AND coalesce(dlq.replay_claimed_at, dlq.replayed_at) >= $2
            AND attempt_run.replay_mode IS NULL
        ), outcomes AS MATERIALIZED (
          SELECT attempts.id,
                 bool_or(impact.dead_letter_id IS NOT NULL) AS succeeded,
                 bool_or(later_run.id IS NOT NULL) AS reopened
          FROM attempts
          LEFT JOIN recovery_impact_events impact ON impact.dead_letter_id = attempts.id
          LEFT JOIN dead_letters later
            ON later.org_id = attempts.org_id
           AND later.run_id = attempts.run_id
           AND later.node_id = attempts.node_id
           AND later.id <> attempts.id
           AND later.created_at > attempts.replay_boundary
          LEFT JOIN runs later_run
            ON later_run.id = later.run_id
           AND later_run.org_id = later.org_id
           AND later_run.replay_mode IS NULL
          GROUP BY attempts.id
        )
        SELECT
          (SELECT count(*) FILTER (WHERE status = 'succeeded') FROM recent_runs)::int AS succeeded,
          (SELECT count(*) FILTER (WHERE status = 'failed') FROM recent_runs)::int AS failed,
          (SELECT count(*) FILTER (WHERE status = 'cancelled') FROM recent_runs)::int AS cancelled,
          (SELECT count(*) FILTER (WHERE status = 'running') FROM recent_runs)::int AS running,
          (SELECT count(*) FILTER (WHERE status = 'queued') FROM recent_runs)::int AS queued,
          (SELECT count(*) FROM recent_runs)::int AS total,
          (SELECT count(*)
             FROM run_nodes node
             JOIN runs run ON run.id = node.run_id
            WHERE run.org_id = $1
              AND run.replay_mode IS NULL
              AND node.status = 'waiting'
              AND node.state_json #>> '{waiting,reason}' = 'Waiting for human approval')::int AS approvals_pending,
          CASE WHEN (SELECT count(*) FROM event_durations WHERE duration_ms > 0) >= 5
            THEN (SELECT percentile_disc(0.95) WITHIN GROUP (ORDER BY duration_ms)
                    FROM event_durations WHERE duration_ms > 0)
            ELSE -1
          END::float8 AS p95_latency_ms,
          (SELECT count(*) FROM attempts)::int AS replay_total_entries,
          (SELECT count(*) FILTER (WHERE succeeded) FROM outcomes)::int AS replayed_success,
          (SELECT count(*) FILTER (WHERE NOT succeeded AND reopened) FROM outcomes)::int AS replayed_and_reopened,
          (SELECT count(*)
             FROM recovery_items item
             JOIN dead_letters dlq ON dlq.org_id = item.org_id AND dlq.id = item.dead_letter_id
             JOIN runs run ON run.org_id = item.org_id AND run.id = dlq.run_id
            WHERE item.org_id = $1
              AND item.status = 'resolved'
              AND item.resolved_at >= $2
              AND run.replay_mode IS NULL)::int AS sla_resolved,
          (SELECT count(*)
             FROM recovery_items item
             JOIN dead_letters dlq ON dlq.org_id = item.org_id AND dlq.id = item.dead_letter_id
             JOIN runs run ON run.org_id = item.org_id AND run.id = dlq.run_id
            WHERE item.org_id = $1
              AND item.status = 'resolved'
              AND item.resolved_at >= $2
              AND item.resolved_at <= item.sla_target_at
              AND run.replay_mode IS NULL)::int AS sla_met
        "#,
    )
    .bind(org_id)
    .bind(since_at)
    .fetch_one(pool)
    .await
}

pub async fn query_cost_by_provider(
    pool: &PgPool,
    org_id: &str,
    since: DateTime<Utc>,
) -> Result<Vec<CostByProviderRow>, sqlx::Error> {
    sqlx::query_as::<_, CostByProviderRow>(
        r#"
        WITH grouped AS (
          SELECT
            CASE WHEN jsonb_typeof(metadata->'provider') = 'string'
              THEN metadata->>'provider' ELSE 'unknown' END AS provider,
            CASE WHEN jsonb_typeof(metadata->'model') = 'string'
              THEN metadata->>'model' ELSE 'unknown' END AS model,
            sum(CASE WHEN jsonb_typeof(metadata->'costUsd') = 'number'
              THEN greatest((metadata->>'costUsd')::double precision, 0) ELSE 0 END)::double precision AS usd,
            sum(greatest(quantity, 0))::double precision AS tokens,
            sum(CASE WHEN jsonb_typeof(metadata->'inputTokens') = 'number'
              THEN greatest((metadata->>'inputTokens')::double precision, 0) ELSE 0 END)::double precision AS input_tokens,
            sum(CASE WHEN jsonb_typeof(metadata->'cachedInputTokens') = 'number'
              THEN greatest((metadata->>'cachedInputTokens')::double precision, 0) ELSE 0 END)::double precision AS cached_input_tokens,
            sum(CASE WHEN jsonb_typeof(metadata->'cacheCreationInputTokens') = 'number'
              THEN greatest((metadata->>'cacheCreationInputTokens')::double precision, 0) ELSE 0 END)::double precision AS cache_creation_input_tokens,
            count(*)::double precision AS calls
          FROM usage_events
          WHERE org_id = $1::text
            AND metric = 'llm.completion'
            AND created_at >= $2::timestamptz
          GROUP BY 1, 2
        ), ranked AS (
          SELECT grouped.*, row_number() OVER (
            ORDER BY usd DESC, tokens DESC, provider, model) AS group_rank
          FROM grouped
        ), bucketed AS (
          SELECT
            CASE WHEN group_rank <= 100 THEN provider ELSE '__other__' END AS provider,
            CASE WHEN group_rank <= 100 THEN model ELSE '__other__' END AS model,
            group_rank > 100 AS aggregated,
            usd, tokens, input_tokens, cached_input_tokens, cache_creation_input_tokens, calls
          FROM ranked
        )
        SELECT
          provider, model,
          sum(usd)::double precision AS usd,
          sum(tokens)::double precision AS tokens,
          sum(input_tokens)::double precision AS input_tokens,
          sum(cached_input_tokens)::double precision AS cached_input_tokens,
          sum(cache_creation_input_tokens)::double precision AS cache_creation_input_tokens,
          sum(calls)::double precision AS calls,
          aggregated
        FROM bucketed
        GROUP BY aggregated, provider, model
        ORDER BY aggregated, usd DESC, tokens DESC, provider, model
        "#,
    )
    .bind(org_id)
    .bind(since)
    .fetch_all(pool)
    .await
}

pub async fn query_recovery_mttr_trend(
    pool: &PgPool,
    org_id: &str,
    since: DateTime<Utc>,
) -> Result<Vec<MttrTrendRow>, sqlx::Error> {
    sqlx::query_as::<_, MttrTrendRow>(
        r#"
        SELECT to_char(date_trunc('day', impact.recovered_at), 'YYYY-MM-DD') AS day,
               round(percentile_cont(0.5) WITHIN GROUP (ORDER BY impact.downtime_ended_ms))::bigint AS median_ms
        FROM recovery_impact_events impact
        JOIN runs run ON run.id = impact.run_id AND run.org_id = impact.org_id
        WHERE impact.org_id = $1 AND impact.recovered_at >= $2 AND run.replay_mode IS NULL
        GROUP BY date_trunc('day', impact.recovered_at)
        ORDER BY date_trunc('day', impact.recovered_at) DESC
        LIMIT 14
        "#,
    )
    .bind(org_id)
    .bind(since)
    .fetch_all(pool)
    .await
}

pub async fn list_resolved_recovery_failure_rows(
    pool: &PgPool,
    org_id: &str,
    since: DateTime<Utc>,
) -> Result<Vec<ResolvedRecoveryFailureRow>, sqlx::Error> {
    sqlx::query_as::<_, ResolvedRecoveryFailureRow>(
        r#"
        SELECT dlq.node_id, dlq.node_json, dlq.error_json
        FROM recovery_impact_events impact
        JOIN dead_letters dlq ON dlq.id = impact.dead_letter_id
        JOIN runs run ON run.id = impact.run_id AND run.org_id = impact.org_id
        WHERE impact.org_id = $1 AND impact.recovered_at >= $2 AND run.replay_mode IS NULL
        ORDER BY impact.recovered_at DESC, impact.dead_letter_id DESC
        LIMIT 10001
        "#,
    )
    .bind(org_id)
    .bind(since)
    .fetch_all(pool)
    .await
}

pub async fn query_time_to_first_action(
    pool: &PgPool,
    org_id: &str,
    since: DateTime<Utc>,
) -> Result<TimeToFirstActionRow, sqlx::Error> {
    sqlx::query_as::<_, TimeToFirstActionRow>(
        r#"
        WITH samples AS (
          SELECT extract(epoch FROM (item.first_action_at - item.created_at))::float8 AS seconds
          FROM recovery_items item
          JOIN dead_letters item_dlq ON item_dlq.org_id = item.org_id AND item_dlq.id = item.dead_letter_id
          JOIN runs item_run ON item_run.org_id = item.org_id AND item_run.id = item_dlq.run_id
          WHERE item.org_id = $1 AND item.created_at >= $2
            AND item.first_action_at IS NOT NULL AND item_run.replay_mode IS NULL
          UNION ALL
          SELECT extract(epoch FROM (coalesce(dlq.replay_claimed_at, dlq.replayed_at) - dlq.created_at))::float8 AS seconds
          FROM dead_letters dlq
          JOIN runs fallback_run ON fallback_run.org_id = dlq.org_id AND fallback_run.id = dlq.run_id
          WHERE dlq.org_id = $1 AND dlq.created_at >= $2
            AND coalesce(dlq.replay_claimed_at, dlq.replayed_at) IS NOT NULL
            AND fallback_run.replay_mode IS NULL
            AND NOT EXISTS (
              SELECT 1 FROM recovery_items item WHERE item.org_id = $1 AND item.dead_letter_id = dlq.id
            )
            AND NOT EXISTS (
              SELECT 1 FROM recovery_item_children child WHERE child.org_id = $1 AND child.dead_letter_id = dlq.id
            )
        )
        SELECT count(*) FILTER (WHERE seconds >= 0)::int AS sample_size,
               coalesce(avg(seconds) FILTER (WHERE seconds >= 0), -1)::float8 AS avg_seconds,
               coalesce(percentile_disc(0.95) WITHIN GROUP (ORDER BY seconds)
                 FILTER (WHERE seconds >= 0), -1)::float8 AS p95_seconds
        FROM samples
        "#,
    )
    .bind(org_id)
    .bind(since)
    .fetch_one(pool)
    .await
}

pub async fn query_recovery_recurrence(
    pool: &PgPool,
    org_id: &str,
    since: DateTime<Utc>,
) -> Result<RecoveryRecurrenceRow, sqlx::Error> {
    sqlx::query_as::<_, RecoveryRecurrenceRow>(
        r#"
        WITH recovered_items AS (
          SELECT item.id AS item_id, item.error_signature, min(impact.recovered_at) AS recovered_at
          FROM recovery_impact_events impact
          JOIN runs impact_run ON impact_run.id = impact.run_id AND impact_run.org_id = impact.org_id
          JOIN recovery_items item ON item.org_id = impact.org_id AND item.dead_letter_id = impact.dead_letter_id
          WHERE impact.org_id = $1 AND impact.recovered_at >= $2 AND impact_run.replay_mode IS NULL
            AND item.error_signature IS NOT NULL
          GROUP BY item.id, item.error_signature
        ), evaluated AS (
          SELECT recovered.item_id,
            (EXISTS (
              SELECT 1 FROM recovery_items later_item
              JOIN dead_letters later_dlq ON later_dlq.org_id = later_item.org_id AND later_dlq.id = later_item.dead_letter_id
              JOIN runs later_run ON later_run.id = later_dlq.run_id AND later_run.org_id = later_item.org_id
              WHERE later_item.org_id = $1 AND later_item.id <> recovered.item_id
                AND later_item.error_signature = recovered.error_signature
                AND later_item.first_occurred_at > recovered.recovered_at
                AND later_item.first_occurred_at <= recovered.recovered_at + interval '7 days'
                AND later_run.replay_mode IS NULL
            ) OR EXISTS (
              SELECT 1 FROM recovery_item_children later_child
              JOIN dead_letters later_dlq ON later_dlq.org_id = later_child.org_id AND later_dlq.id = later_child.dead_letter_id
              JOIN runs later_run ON later_run.id = later_dlq.run_id AND later_run.org_id = later_child.org_id
              WHERE later_child.org_id = $1 AND later_child.recovery_item_id = recovered.item_id
                AND later_child.occurred_at > recovered.recovered_at
                AND later_child.occurred_at <= recovered.recovered_at + interval '7 days'
                AND later_run.replay_mode IS NULL
            )) AS recurred
          FROM recovered_items recovered
        )
        SELECT count(*)::int AS resolved,
               count(*) FILTER (WHERE recurred)::int AS recurred
        FROM evaluated
        "#,
    )
    .bind(org_id)
    .bind(since)
    .fetch_one(pool)
    .await
}

pub async fn list_dead_letter_failure_samples(
    pool: &PgPool,
    org_id: &str,
    since: DateTime<Utc>,
) -> Result<Vec<DeadLetterFailureSampleRow>, sqlx::Error> {
    sqlx::query_as::<_, DeadLetterFailureSampleRow>(
        r#"
        SELECT dl.id, dl.run_id, dl.node_id, dl.error_json, dl.created_at, r.input_json
        FROM dead_letters dl
        JOIN runs r ON r.id = dl.run_id
        WHERE dl.org_id = $1
          AND dl.created_at >= $2
          AND r.replay_mode IS NULL
        ORDER BY dl.created_at DESC
        LIMIT 500
        "#,
    )
    .bind(org_id)
    .bind(since)
    .fetch_all(pool)
    .await
}

pub async fn list_failed_run_node_samples(
    pool: &PgPool,
    org_id: &str,
    since: DateTime<Utc>,
) -> Result<Vec<FailedRunNodeSampleRow>, sqlx::Error> {
    sqlx::query_as::<_, FailedRunNodeSampleRow>(
        r#"
        SELECT rn.run_id, rn.node_id, rn.error_json, rn.finished_at, r.input_json
        FROM run_nodes rn
        JOIN runs r ON r.id = rn.run_id
        WHERE r.org_id = $1
          AND rn.status = 'failed'
          AND r.replay_mode IS NULL
          AND (rn.finished_at >= $2 OR (rn.finished_at IS NULL AND r.created_at >= $2))
        ORDER BY COALESCE(rn.finished_at, r.created_at) DESC
        LIMIT 500
        "#,
    )
    .bind(org_id)
    .bind(since)
    .fetch_all(pool)
    .await
}

pub async fn query_recurred_cluster_signatures(
    pool: &PgPool,
    org_id: &str,
    since: DateTime<Utc>,
) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar::<_, String>(
        r#"
        WITH recovered_items AS (
          SELECT item.id AS item_id, item.error_signature, min(impact.recovered_at) AS recovered_at
          FROM recovery_impact_events impact
          JOIN runs impact_run ON impact_run.id = impact.run_id AND impact_run.org_id = impact.org_id
          JOIN recovery_items item ON item.org_id = impact.org_id AND item.dead_letter_id = impact.dead_letter_id
          WHERE impact.org_id = $1 AND impact.recovered_at >= $2 AND impact_run.replay_mode IS NULL
            AND item.error_signature IS NOT NULL
          GROUP BY item.id, item.error_signature
        )
        SELECT DISTINCT recovered.error_signature::text AS signature
        FROM recovered_items recovered
        WHERE EXISTS (
          SELECT 1 FROM recovery_items later_item
          JOIN dead_letters later_dlq ON later_dlq.org_id = later_item.org_id AND later_dlq.id = later_item.dead_letter_id
          JOIN runs later_run ON later_run.id = later_dlq.run_id AND later_run.org_id = later_item.org_id
          WHERE later_item.org_id = $1 AND later_item.id <> recovered.item_id
            AND later_item.error_signature = recovered.error_signature
            AND later_item.first_occurred_at > recovered.recovered_at
            AND later_item.first_occurred_at <= recovered.recovered_at + interval '7 days'
            AND later_run.replay_mode IS NULL
        )
        "#,
    )
    .bind(org_id)
    .bind(since)
    .fetch_all(pool)
    .await
}

pub async fn get_decision_event(
    pool: &PgPool,
    id: &str,
    run_id: &str,
    node_id: &str,
) -> Result<Option<DecisionEventRow>, sqlx::Error> {
    sqlx::query_as::<_, DecisionEventRow>(
        r#"
        SELECT id, run_id, node_id, payload
        FROM run_events
        WHERE id = $1 AND run_id = $2 AND node_id = $3 AND type = 'decision.made'
        "#,
    )
    .bind(id)
    .bind(run_id)
    .bind(node_id)
    .fetch_optional(pool)
    .await
}
