use chrono::{DateTime, Utc};
use serde_json::value::RawValue;
use sqlx::types::Json;
use sqlx::{FromRow, PgPool};

#[derive(Debug, Clone, FromRow)]
pub struct DrillOutcomeFactsRow {
    pub root_created_at: Option<DateTime<Utc>>,
    pub root_status: String,
    pub latest_dead_letter_id: Option<String>,
    pub latest_status: Option<String>,
    pub attempt_count: i32,
    pub chain_capped: bool,
    pub replay_started_at: Option<DateTime<Utc>>,
    pub recovered_at: Option<DateTime<Utc>>,
    pub accepted_item_at: Option<DateTime<Utc>>,
    pub accepted_audit_at: Option<DateTime<Utc>>,
    pub recurred_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct RecoveryValidationDbRow {
    pub run_id: String,
    pub run_created_at: DateTime<Utc>,
    pub pack_id: String,
    pub fixture_id: String,
    pub failure_mode: String,
    pub recovery_path: String,
    pub sample_capped: bool,
    pub root_dead_letter_id: Option<String>,
    pub root_created_at: Option<DateTime<Utc>>,
    pub root_status: Option<String>,
    pub latest_dead_letter_id: Option<String>,
    pub latest_status: Option<String>,
    pub attempt_count: Option<i32>,
    pub chain_capped: Option<bool>,
    pub replay_started_at: Option<DateTime<Utc>>,
    pub recovered_at: Option<DateTime<Utc>>,
    pub recovered_by: Option<String>,
    pub accepted_item_at: Option<DateTime<Utc>>,
    pub accepted_item_by: Option<String>,
    pub accepted_audit_at: Option<DateTime<Utc>>,
    pub accepted_audit_by: Option<String>,
    pub recurred_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct RecoveryHeatmapRow {
    pub day: String,
    pub failures: i32,
    pub recovered: i32,
    pub mttr_seconds: f64,
}

#[derive(Debug, Clone, FromRow)]
pub struct DeadLetterStatusCountRow {
    pub status: String,
    pub count: i64,
}

#[derive(Debug, Clone, FromRow)]
pub struct ReplayCampaignRow {
    pub id: String,
    pub org_id: String,
    pub name: String,
    pub cluster_signature: String,
    pub filter_json: Json<Box<RawValue>>,
    pub pacing_ms: i32,
    pub status: String,
    pub total_count: i32,
    pub replayed_count: i32,
    pub failed_count: i32,
    pub cancelled_count: i32,
    pub created_by: String,
    pub cancelled_by: Option<String>,
    pub next_dispatch_at: DateTime<Utc>,
    pub started_at: DateTime<Utc>,
    pub completed_at: Option<DateTime<Utc>>,
    pub cancelled_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct ReplayCampaignItemRow {
    pub id: String,
    pub org_id: String,
    pub campaign_id: String,
    pub dead_letter_id: String,
    pub run_id: Option<String>,
    pub node_id: Option<String>,
    pub position: i32,
    pub status: String,
    pub attempt_count: i32,
    pub error: Option<String>,
    pub completed_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct DeadLetterForPlaybookRow {
    pub id: String,
    pub node_id: String,
    pub workflow_json: Option<Json<Box<RawValue>>>,
    pub node_json: Option<Json<Box<RawValue>>>,
    pub error_json: Option<Json<Box<RawValue>>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct RecoveryPlaybookRow {
    pub id: String,
    pub org_id: String,
    pub workflow_id: Option<String>,
    pub signature: String,
    pub version: i32,
    pub status: String,
    pub title: String,
    pub instructions_markdown: String,
    pub source_workflow_version_id: String,
    pub approach_label: String,
    pub successful_uses: i32,
    pub regressions: i32,
    pub last_validated_at: Option<DateTime<Utc>>,
    pub activated_at: Option<DateTime<Utc>>,
    pub retired_at: Option<DateTime<Utc>>,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
}

const DRILL_OUTCOME_FACTS_SQL: &str = r#"
WITH root AS (
  SELECT id, org_id, run_id, node_id, status, created_at
  FROM dead_letters WHERE org_id = $1 AND id = $2 LIMIT 1
), chain_scan AS MATERIALIZED (
  SELECT dl.id, dl.status, dl.created_at,
         COALESCE(dl.replay_claimed_at, dl.replayed_at) AS replay_started_at,
         impact.recovered_at
  FROM root
  JOIN dead_letters dl ON dl.org_id = root.org_id
    AND dl.run_id = root.run_id AND dl.node_id = root.node_id
    AND (dl.id = root.id OR (root.created_at IS NOT NULL AND dl.created_at >= root.created_at))
  LEFT JOIN recovery_impact_events impact
    ON impact.org_id = root.org_id AND impact.dead_letter_id = dl.id
  ORDER BY dl.created_at ASC NULLS FIRST, dl.id ASC
  LIMIT 101
), chain AS MATERIALIZED (
  SELECT * FROM chain_scan ORDER BY created_at ASC NULLS FIRST, id ASC LIMIT 100
), latest AS (
  SELECT id, status FROM chain ORDER BY created_at DESC NULLS LAST, id DESC LIMIT 1
), recovered AS (
  SELECT recovered_at FROM chain WHERE recovered_at IS NOT NULL ORDER BY recovered_at ASC LIMIT 1
), accepted_item AS (
  SELECT min(item.resolved_at) AS accepted_at FROM recovery_items item
  WHERE item.org_id = $1 AND item.resolution_reason = 'accepted_loss'
    AND item.resolved_at IS NOT NULL AND (
      item.dead_letter_id IN (SELECT id FROM chain)
      OR EXISTS (
        SELECT 1 FROM recovery_item_children child
        WHERE child.org_id = item.org_id AND child.recovery_item_id = item.id
          AND child.dead_letter_id IN (SELECT id FROM chain)
      )
    )
), accepted_audit AS (
  SELECT min(a.created_at) AS accepted_at FROM audit_logs a
  WHERE a.org_id = $1 AND a.action = 'dlq.resolved' AND a.target_type = 'dlq'
    AND a.target_id IN (SELECT id FROM chain)
), root_item AS (
  SELECT item.id, item.error_signature FROM recovery_items item
  WHERE item.org_id = $1 AND item.error_signature IS NOT NULL
    AND (
      item.dead_letter_id IN (SELECT id FROM chain)
      OR EXISTS (
        SELECT 1 FROM recovery_item_children child
        WHERE child.org_id = item.org_id AND child.recovery_item_id = item.id
          AND child.dead_letter_id IN (SELECT id FROM chain)
      )
    )
  ORDER BY item.created_at ASC NULLS LAST, item.id ASC LIMIT 1
), recurrence AS (
  SELECT min(candidate_at) AS recurred_at FROM (
    SELECT later_item.first_occurred_at AS candidate_at
    FROM root_item CROSS JOIN recovered
    JOIN recovery_items later_item ON later_item.org_id = $1
      AND later_item.id <> root_item.id
      AND later_item.error_signature = root_item.error_signature
    JOIN dead_letters later_dlq ON later_dlq.org_id = later_item.org_id
      AND later_dlq.id = later_item.dead_letter_id
    JOIN runs later_run ON later_run.org_id = later_item.org_id
      AND later_run.id = later_dlq.run_id
    WHERE later_item.first_occurred_at > recovered.recovered_at
      AND later_item.first_occurred_at <= recovered.recovered_at + interval '7 days'
      AND later_run.replay_mode IS NULL

    UNION ALL

    SELECT child.occurred_at AS candidate_at
    FROM root_item CROSS JOIN recovered
    JOIN recovery_item_children child ON child.org_id = $1
      AND child.recovery_item_id = root_item.id
    JOIN dead_letters child_dlq ON child_dlq.org_id = child.org_id
      AND child_dlq.id = child.dead_letter_id
    JOIN runs child_run ON child_run.org_id = child.org_id
      AND child_run.id = child_dlq.run_id
    WHERE child.occurred_at > recovered.recovered_at
      AND child.occurred_at <= recovered.recovered_at + interval '7 days'
      AND child_run.replay_mode IS NULL
  ) candidates
)
SELECT root.created_at AS root_created_at,
       root.status AS root_status,
       latest.id AS latest_dead_letter_id,
       latest.status AS latest_status,
       (SELECT count(*)::int FROM chain) AS attempt_count,
       (SELECT count(*) > 100 FROM chain_scan) AS chain_capped,
       (SELECT min(replay_started_at) FROM chain) AS replay_started_at,
       recovered.recovered_at,
       accepted_item.accepted_at AS accepted_item_at,
       accepted_audit.accepted_at AS accepted_audit_at,
       recurrence.recurred_at
FROM root
LEFT JOIN latest ON true
LEFT JOIN recovered ON true
LEFT JOIN accepted_item ON true
LEFT JOIN accepted_audit ON true
LEFT JOIN recurrence ON true
"#;

const RECOVERY_VALIDATION_SQL: &str = r#"
WITH drill_scan AS MATERIALIZED (
  SELECT
    run.id AS run_id,
    run.created_at AS run_created_at,
    left(run.input_json->'drill'->>'packId', 120) AS pack_id,
    left(run.input_json->'drill'->>'fixtureId', 120) AS fixture_id,
    left(run.input_json->'drill'->>'failureMode', 120) AS failure_mode,
    left(run.input_json->'drill'->>'recoveryPath', 120) AS recovery_path
  FROM runs run
  WHERE run.org_id = $1
    AND run.created_at >= $2
    AND run.input_json->'drill'->>'kind' = 'solution_pack_drill'
    AND nullif(run.input_json->'drill'->>'packId', '') IS NOT NULL
    AND nullif(run.input_json->'drill'->>'fixtureId', '') IS NOT NULL
    AND nullif(run.input_json->'drill'->>'failureMode', '') IS NOT NULL
    AND nullif(run.input_json->'drill'->>'recoveryPath', '') IS NOT NULL
  ORDER BY run.created_at DESC, run.id DESC
  LIMIT 101
), drill_runs AS MATERIALIZED (
  SELECT * FROM drill_scan ORDER BY run_created_at DESC, run_id DESC LIMIT 100
)
SELECT
  drill.run_id,
  drill.run_created_at,
  drill.pack_id,
  drill.fixture_id,
  drill.failure_mode,
  drill.recovery_path,
  (SELECT count(*) > 100 FROM drill_scan) AS sample_capped,
  root.id AS root_dead_letter_id,
  root.created_at AS root_created_at,
  root.status AS root_status,
  facts.latest_dead_letter_id,
  facts.latest_status,
  facts.attempt_count,
  facts.chain_capped,
  facts.replay_started_at,
  facts.recovered_at,
  facts.recovered_by,
  facts.accepted_item_at,
  facts.accepted_item_by,
  facts.accepted_audit_at,
  facts.accepted_audit_by,
  facts.recurred_at
FROM drill_runs drill
LEFT JOIN LATERAL (
  SELECT dl.id, dl.created_at, dl.status, dl.node_id
  FROM dead_letters dl
  WHERE dl.org_id = $1 AND dl.run_id = drill.run_id
  ORDER BY dl.created_at ASC NULLS FIRST, dl.id ASC
  LIMIT 1
) root ON true
LEFT JOIN LATERAL (
  WITH chain_scan AS MATERIALIZED (
    SELECT
      dl.id,
      dl.status,
      dl.created_at,
      coalesce(dl.replay_claimed_at, dl.replayed_at) AS replay_started_at,
      impact.recovered_at,
      impact.user_id AS recovered_by
    FROM dead_letters dl
    LEFT JOIN recovery_impact_events impact
      ON impact.org_id = $1 AND impact.dead_letter_id = dl.id
    WHERE dl.org_id = $1
      AND dl.run_id = drill.run_id
      AND dl.node_id = root.node_id
      AND (
        dl.id = root.id
        OR (root.created_at IS NOT NULL AND dl.created_at >= root.created_at)
      )
    ORDER BY dl.created_at ASC NULLS FIRST, dl.id ASC
    LIMIT 101
  ), chain AS MATERIALIZED (
    SELECT * FROM chain_scan ORDER BY created_at ASC NULLS FIRST, id ASC LIMIT 100
  ), latest AS (
    SELECT id, status FROM chain ORDER BY created_at DESC NULLS LAST, id DESC LIMIT 1
  ), recovered AS (
    SELECT recovered_at, recovered_by FROM chain
    WHERE recovered_at IS NOT NULL ORDER BY recovered_at ASC LIMIT 1
  ), accepted_item AS (
    SELECT item.resolved_at AS accepted_at, item.resolved_by AS accepted_by
    FROM recovery_items item
    WHERE item.org_id = $1
      AND item.resolution_reason = 'accepted_loss'
      AND item.resolved_at IS NOT NULL
      AND (
        item.dead_letter_id IN (SELECT id FROM chain)
        OR EXISTS (
          SELECT 1 FROM recovery_item_children child
          WHERE child.org_id = item.org_id AND child.recovery_item_id = item.id
            AND child.dead_letter_id IN (SELECT id FROM chain)
        )
      )
    ORDER BY item.resolved_at ASC, item.id ASC
    LIMIT 1
  ), accepted_audit AS (
    SELECT audit.created_at AS accepted_at, audit.user_id AS accepted_by
    FROM audit_logs audit
    WHERE audit.org_id = $1
      AND audit.action = 'dlq.resolved'
      AND audit.target_type = 'dlq'
      AND audit.target_id IN (SELECT id FROM chain)
    ORDER BY audit.created_at ASC NULLS LAST, audit.id ASC
    LIMIT 1
  ), root_item AS (
    SELECT item.id, item.error_signature
    FROM recovery_items item
    WHERE item.org_id = $1
      AND item.error_signature IS NOT NULL
      AND (
        item.dead_letter_id IN (SELECT id FROM chain)
        OR EXISTS (
          SELECT 1 FROM recovery_item_children child
          WHERE child.org_id = item.org_id AND child.recovery_item_id = item.id
            AND child.dead_letter_id IN (SELECT id FROM chain)
        )
      )
    ORDER BY item.created_at ASC NULLS LAST, item.id ASC
    LIMIT 1
  ), recurrence AS (
    SELECT min(candidate_at) AS recurred_at FROM (
      SELECT later_item.first_occurred_at AS candidate_at
      FROM root_item CROSS JOIN recovered
      JOIN recovery_items later_item ON later_item.org_id = $1
        AND later_item.id <> root_item.id
        AND later_item.error_signature = root_item.error_signature
      JOIN dead_letters later_dlq ON later_dlq.org_id = later_item.org_id
        AND later_dlq.id = later_item.dead_letter_id
      JOIN runs later_run ON later_run.org_id = later_item.org_id
        AND later_run.id = later_dlq.run_id
      WHERE later_item.first_occurred_at > recovered.recovered_at
        AND later_item.first_occurred_at <= recovered.recovered_at + interval '7 days'
        AND later_run.replay_mode IS NULL

      UNION ALL

      SELECT child.occurred_at AS candidate_at
      FROM root_item CROSS JOIN recovered
      JOIN recovery_item_children child ON child.org_id = $1
        AND child.recovery_item_id = root_item.id
      JOIN dead_letters child_dlq ON child_dlq.org_id = child.org_id
        AND child_dlq.id = child.dead_letter_id
      JOIN runs child_run ON child_run.org_id = child.org_id
        AND child_run.id = child_dlq.run_id
      WHERE child.occurred_at > recovered.recovered_at
        AND child.occurred_at <= recovered.recovered_at + interval '7 days'
        AND child_run.replay_mode IS NULL
    ) candidates
  )
  SELECT
    latest.id AS latest_dead_letter_id,
    latest.status AS latest_status,
    (SELECT count(*)::int FROM chain) AS attempt_count,
    (SELECT count(*) > 100 FROM chain_scan) AS chain_capped,
    (SELECT min(replay_started_at) FROM chain) AS replay_started_at,
    recovered.recovered_at,
    recovered.recovered_by,
    accepted_item.accepted_at AS accepted_item_at,
    accepted_item.accepted_by AS accepted_item_by,
    accepted_audit.accepted_at AS accepted_audit_at,
    accepted_audit.accepted_by AS accepted_audit_by,
    recurrence.recurred_at
  FROM latest
  LEFT JOIN recovered ON true
  LEFT JOIN accepted_item ON true
  LEFT JOIN accepted_audit ON true
  LEFT JOIN recurrence ON true
) facts ON root.id IS NOT NULL
ORDER BY drill.run_created_at DESC, drill.run_id DESC
"#;

pub async fn query_drill_outcome_facts(
    pool: &PgPool,
    org_id: &str,
    dead_letter_id: &str,
) -> Result<Option<DrillOutcomeFactsRow>, sqlx::Error> {
    sqlx::query_as::<_, DrillOutcomeFactsRow>(DRILL_OUTCOME_FACTS_SQL)
        .bind(org_id)
        .bind(dead_letter_id)
        .fetch_optional(pool)
        .await
}

pub async fn query_recovery_validation_rows(
    pool: &PgPool,
    org_id: &str,
    since: DateTime<Utc>,
) -> Result<Vec<RecoveryValidationDbRow>, sqlx::Error> {
    sqlx::query_as::<_, RecoveryValidationDbRow>(RECOVERY_VALIDATION_SQL)
        .bind(org_id)
        .bind(since)
        .fetch_all(pool)
        .await
}

pub async fn count_dead_letters_by_status(
    pool: &PgPool,
    org_id: &str,
) -> Result<Vec<DeadLetterStatusCountRow>, sqlx::Error> {
    sqlx::query_as::<_, DeadLetterStatusCountRow>(
        r#"
        SELECT status, count(*) AS count
        FROM dead_letters
        WHERE org_id = $1 AND replay_mode IS NULL
        GROUP BY status
        "#,
    )
    .bind(org_id)
    .fetch_all(pool)
    .await
}

pub async fn query_operator_recovery_count(
    pool: &PgPool,
    org_id: &str,
    user_id: Option<&str>,
    since: DateTime<Utc>,
) -> Result<i32, sqlx::Error> {
    sqlx::query_scalar::<_, i32>(
        r#"
        SELECT count(*)::int AS recovered
        FROM recovery_impact_events impact
        JOIN runs r ON r.id = impact.run_id AND r.org_id = impact.org_id
        WHERE impact.org_id = $1 AND impact.user_id = $2
          AND impact.recovered_at >= $3 AND r.replay_mode IS NULL
        "#,
    )
    .bind(org_id)
    .bind(user_id)
    .bind(since)
    .fetch_one(pool)
    .await
}

pub async fn query_recovery_heatmap(
    pool: &PgPool,
    org_id: &str,
    since: DateTime<Utc>,
) -> Result<Vec<RecoveryHeatmapRow>, sqlx::Error> {
    sqlx::query_as::<_, RecoveryHeatmapRow>(
        r#"
        SELECT to_char(date_trunc('day', dl.created_at), 'YYYY-MM-DD')::text AS day,
               count(*)::int AS failures,
               count(impact.dead_letter_id)::int AS recovered,
               (coalesce(percentile_cont(0.5) WITHIN GROUP (ORDER BY impact.downtime_ended_ms), 0) / 1000)::float8 AS mttr_seconds
        FROM dead_letters dl
        JOIN runs r ON r.id = dl.run_id AND r.org_id = dl.org_id
        LEFT JOIN recovery_impact_events impact ON impact.dead_letter_id = dl.id AND impact.org_id = dl.org_id
        WHERE dl.org_id = $1 AND dl.created_at >= $2 AND r.replay_mode IS NULL
        GROUP BY date_trunc('day', dl.created_at)
        ORDER BY date_trunc('day', dl.created_at) ASC
        LIMIT 90
        "#,
    )
    .bind(org_id)
    .bind(since)
    .fetch_all(pool)
    .await
}

pub async fn list_replay_campaigns(
    pool: &PgPool,
    org_id: &str,
    limit: i32,
) -> Result<Vec<ReplayCampaignRow>, sqlx::Error> {
    sqlx::query_as::<_, ReplayCampaignRow>(
        r#"
        SELECT id, org_id, name, cluster_signature, filter_json, pacing_ms, status,
               total_count, replayed_count, failed_count, cancelled_count,
               created_by, cancelled_by, next_dispatch_at, started_at,
               completed_at, cancelled_at, created_at, updated_at
        FROM replay_campaigns
        WHERE org_id = $1
        ORDER BY created_at DESC
        LIMIT $2
        "#,
    )
    .bind(org_id)
    .bind(limit)
    .fetch_all(pool)
    .await
}

pub async fn get_replay_campaign(
    pool: &PgPool,
    org_id: &str,
    id: &str,
) -> Result<Option<ReplayCampaignRow>, sqlx::Error> {
    sqlx::query_as::<_, ReplayCampaignRow>(
        r#"
        SELECT id, org_id, name, cluster_signature, filter_json, pacing_ms, status,
               total_count, replayed_count, failed_count, cancelled_count,
               created_by, cancelled_by, next_dispatch_at, started_at,
               completed_at, cancelled_at, created_at, updated_at
        FROM replay_campaigns
        WHERE org_id = $1 AND id = $2
        "#,
    )
    .bind(org_id)
    .bind(id)
    .fetch_optional(pool)
    .await
}

pub async fn list_replay_campaign_items(
    pool: &PgPool,
    org_id: &str,
    campaign_id: &str,
) -> Result<Vec<ReplayCampaignItemRow>, sqlx::Error> {
    sqlx::query_as::<_, ReplayCampaignItemRow>(
        r#"
        SELECT i.id, i.org_id, i.campaign_id, i.dead_letter_id,
               d.run_id, d.node_id, i.position, i.status, i.attempt_count,
               i.error, i.completed_at, i.created_at
        FROM replay_campaign_items i
        LEFT JOIN dead_letters d ON d.org_id = i.org_id AND d.id = i.dead_letter_id
        WHERE i.org_id = $1 AND i.campaign_id = $2
        ORDER BY i.position
        "#,
    )
    .bind(org_id)
    .bind(campaign_id)
    .fetch_all(pool)
    .await
}

pub async fn cancel_running_replay_campaign(
    pool: &PgPool,
    org_id: &str,
    id: &str,
    cancelled_by: &str,
) -> Result<Option<ReplayCampaignRow>, sqlx::Error> {
    sqlx::query_as::<_, ReplayCampaignRow>(
        r#"
        WITH cancelled AS (
          UPDATE replay_campaign_items i
          SET status = 'cancelled', completed_at = now()
          WHERE i.org_id = $1 AND i.campaign_id = $2 AND i.status = 'pending'
            AND EXISTS (
              SELECT 1 FROM replay_campaigns c
              WHERE c.org_id = $1 AND c.id = $2 AND c.status = 'running')
          RETURNING i.id)
        UPDATE replay_campaigns
        SET status = 'cancelled', cancelled_by = $3, cancelled_at = now(), updated_at = now(),
            cancelled_count = replay_campaigns.cancelled_count + (SELECT count(*) FROM cancelled)
        WHERE replay_campaigns.org_id = $1 AND replay_campaigns.id = $2
          AND replay_campaigns.status = 'running'
        RETURNING id, org_id, name, cluster_signature, filter_json, pacing_ms, status,
                  total_count, replayed_count, failed_count, cancelled_count,
                  created_by, cancelled_by, next_dispatch_at, started_at,
                  completed_at, cancelled_at, created_at, updated_at
        "#,
    )
    .bind(org_id)
    .bind(id)
    .bind(cancelled_by)
    .fetch_optional(pool)
    .await
}

pub async fn get_dead_letter_for_playbook(
    pool: &PgPool,
    org_id: &str,
    id: &str,
) -> Result<Option<DeadLetterForPlaybookRow>, sqlx::Error> {
    sqlx::query_as::<_, DeadLetterForPlaybookRow>(
        r#"
        SELECT id, node_id, workflow_json, node_json, error_json
        FROM dead_letters
        WHERE id = $1 AND org_id = $2
        "#,
    )
    .bind(id)
    .bind(org_id)
    .fetch_optional(pool)
    .await
}

pub async fn find_matching_active_playbook(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
    signature: &str,
) -> Result<Option<RecoveryPlaybookRow>, sqlx::Error> {
    sqlx::query_as::<_, RecoveryPlaybookRow>(
        r#"
        SELECT p.id, p.org_id, p.workflow_id, p.signature, p.version, p.status,
               p.title, p.instructions_markdown, p.source_workflow_version_id,
               p.approach_label, p.successful_uses, p.regressions,
               p.last_validated_at, p.activated_at, p.retired_at,
               p.created_at, p.updated_at
        FROM recovery_playbooks p
        WHERE p.org_id = $1 AND p.workflow_id = $2 AND p.signature = $3 AND p.status = 'active'
          AND EXISTS (
            SELECT 1 FROM workflows w
            WHERE w.id = p.workflow_id AND w.org_id = p.org_id AND w.deleted_at IS NULL
          )
          AND EXISTS (
            SELECT 1 FROM workflow_versions v
            WHERE v.id = p.source_workflow_version_id
              AND v.org_id = p.org_id AND v.workflow_id = p.workflow_id
          )
        ORDER BY p.version DESC
        LIMIT 1
        "#,
    )
    .bind(org_id)
    .bind(workflow_id)
    .bind(signature)
    .fetch_optional(pool)
    .await
}

pub async fn get_recovery_playbook(
    pool: &PgPool,
    org_id: &str,
    id: &str,
) -> Result<Option<RecoveryPlaybookRow>, sqlx::Error> {
    sqlx::query_as::<_, RecoveryPlaybookRow>(
        r#"
        SELECT id, org_id, workflow_id, signature, version, status,
               title, instructions_markdown, source_workflow_version_id,
               approach_label, successful_uses, regressions,
               last_validated_at, activated_at, retired_at,
               created_at, updated_at
        FROM recovery_playbooks
        WHERE org_id = $1 AND id = $2
        "#,
    )
    .bind(org_id)
    .bind(id)
    .fetch_optional(pool)
    .await
}

pub enum ActivatePlaybookError {
    NotFound,
    InvalidStatus,
    Conflict,
    Db(sqlx::Error),
}

pub async fn activate_playbook(
    pool: &PgPool,
    org_id: &str,
    id: &str,
    actor: Option<&str>,
) -> Result<RecoveryPlaybookRow, ActivatePlaybookError> {
    let mut tx = pool.begin().await.map_err(ActivatePlaybookError::Db)?;
    let current = sqlx::query_as::<_, RecoveryPlaybookRow>(
        r#"
        SELECT id, org_id, workflow_id, signature, version, status,
               title, instructions_markdown, source_workflow_version_id,
               approach_label, successful_uses, regressions,
               last_validated_at, activated_at, retired_at,
               created_at, updated_at
        FROM recovery_playbooks
        WHERE org_id = $1 AND id = $2
        "#,
    )
    .bind(org_id)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(ActivatePlaybookError::Db)?
    .ok_or(ActivatePlaybookError::NotFound)?;

    if current.status != "draft" {
        return Err(ActivatePlaybookError::InvalidStatus);
    }

    sqlx::query(
        r#"
        UPDATE recovery_playbooks
        SET status = 'retired', retired_at = now(), updated_at = now(), updated_by = $4
        WHERE org_id = $1 AND workflow_id = $2 AND signature = $3 AND status = 'active' AND id <> $5
        "#,
    )
    .bind(org_id)
    .bind(&current.workflow_id)
    .bind(&current.signature)
    .bind(actor)
    .bind(id)
    .execute(&mut *tx)
    .await
    .map_err(ActivatePlaybookError::Db)?;

    let activated = sqlx::query(
        r#"
        UPDATE recovery_playbooks
        SET status = 'active', activated_at = now(), retired_at = NULL,
            updated_at = now(), updated_by = $3
        WHERE org_id = $1 AND id = $2 AND status = 'draft'
        "#,
    )
    .bind(org_id)
    .bind(id)
    .bind(actor)
    .execute(&mut *tx)
    .await
    .map_err(|err| {
        if matches!(&err, sqlx::Error::Database(e) if e.code().as_deref() == Some("23505")) {
            ActivatePlaybookError::Conflict
        } else {
            ActivatePlaybookError::Db(err)
        }
    })?;

    if activated.rows_affected() == 0 {
        return Err(ActivatePlaybookError::InvalidStatus);
    }

    tx.commit().await.map_err(|err| {
        if matches!(&err, sqlx::Error::Database(e) if e.code().as_deref() == Some("23505")) {
            ActivatePlaybookError::Conflict
        } else {
            ActivatePlaybookError::Db(err)
        }
    })?;

    get_recovery_playbook(pool, org_id, id)
        .await
        .map_err(ActivatePlaybookError::Db)?
        .ok_or(ActivatePlaybookError::NotFound)
}

pub async fn retire_recovery_playbook(
    pool: &PgPool,
    org_id: &str,
    id: &str,
    actor: Option<&str>,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        r#"
        UPDATE recovery_playbooks
        SET status = 'retired', retired_at = now(), updated_at = now(), updated_by = $3
        WHERE org_id = $1 AND id = $2 AND status <> 'retired'
        "#,
    )
    .bind(org_id)
    .bind(id)
    .bind(actor)
    .execute(pool)
    .await?;
    Ok(res.rows_affected())
}
